# Issue 0217: `meta.FunctionBuilder` / `ImplBuilder` Synthesizes 100%-Safe Bodyless `extern "C"` Functions Calling Arbitrary C Symbols Without `unsafe`

- **Severity**: Sev-0 (100%-safe FFI safety bypass — allows arbitrary foreign C symbol invocation such as `exit`, `free`, `memcpy`, `system` without `unsafe`)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `comptime_vm::synth::{stage_impl, stage_function}` rejects non-`unsafe` bodyless synthesized declarations, and `commit_to_fcu` enforces `DeclFlags::IS_UNSAFE`/`UnsafeFunction`/`SafetyLevel::Unsafe` defense-in-depth; regression-tested in `fcu_comptime_vm_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/vm.rs`: lines 7780–7822 (`build_impl` / `build_trait_impl` / `parse_staged_method_def` read `abi`, `link_name`, `body_source`, `is_unsafe` without requiring `is_unsafe == true` for bodyless foreign-ABI declarations)
  - `compiler/comptime_vm/src/synth.rs`: lines 1883–1925 (`commit_to_fcu` sets `DeclFlags::C_ABI` + `DeclAttrBits::NO_MANGLE` on bodyless `m.abi.is_some()` methods without forcing `DeclFlags::IS_UNSAFE` or rejecting safe foreign-ABI declarations)
  - `library/meta/definitions/functions.fl`: `FunctionBuilder.validate()` does not require `is_unsafe` for bodyless foreign-ABI declarations

## Authoritative Semantics (`docs/`)
- `docs/ffi/c-abi.md` & Issue `0080`: All bodyless foreign-ABI (`extern "C"`, `system`, `stdcall`, `win64`, `sysv64`) declarations invoke unverified external machine code and MUST be `unsafe` (requiring an `unsafe` block or `unsafe fn` at every call site). Comptime item synthesis (`meta.FunctionBuilder` / `ImplBuilder`) must not weaken Flurry's `unsafe` boundary.

## Root Cause Analysis

In `compiler/comptime_vm/src/synth.rs:1883-1925`:
```rust
if m.is_unsafe {
    m_flags |= DeclFlags::IS_UNSAFE;
}
...
if let Some(abi) = m.abi {
    m_flags |= DeclFlags::C_ABI;
    ...
}
if m.abi.is_some() && m.body_source.is_none() {
    m_attrs |= DeclAttrBits::NO_MANGLE;
}
```
When comptime code builds a bodyless method via `FunctionBuilder` with `fb.set_abi(.C)` and `fb.set_link_name("exit")` (or `"free"`, `"memcpy"`, `"system"`), leaving `is_unsafe = false` (the default), `commit_to_fcu` publishes a **safe** `DeclFlags::C_ABI | DeclAttrBits::NO_MANGLE` external function binding directly into the FCU. Any 100%-safe runtime function can then call `Gate.forged_exit(42)` (or `Gate.forged_free(0xdeadbeef)` -> `SIGSEGV`) without writing `unsafe`, completely bypassing the Issue `0080` foreign-FFI safety gate!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w67_wave7/verify_w67_soundness.py`
```text
[PASS] Meta FunctionBuilder safe extern C violation: SAT (arbitrary C symbol callable without unsafe)
```

## Minimal Self-Contained Repro (100% Safe Flurry, ZERO `unsafe`)
File: `tmp/formals/deep-audit/round-84a05d05/w67_wave7/w67_4e_meta_safe_extern_c_call.fl`
```flurry
use meta.{StructBuilder, ImplBuilder, FunctionBuilder, ParamSpec, Visibility};

comptime fn make_gate() -> Type {
    var sb = StructBuilder.new(.name = .Gate);
    sb.add_field(.dummy, i32);
    let GateTy = sb.Build()! { _ => i32 };

    var ib = ImplBuilder.new_inherent(GateTy);
    var fb = FunctionBuilder.new(.forged_exit, void);
    fb.set_visibility(Visibility.public);
    fb.set_abi(.C);
    fb.set_link_name("exit");
    fb.add_param(ParamSpec.new(.code, i32));
    -- NOT marked unsafe! Calls C `exit(42)` directly from 100%-safe code!
    ib.add_method(fb);
    let _ = ib.publish()! { _ => return GateTy, };
    GateTy
}

typealias Gate = make_gate();

pub fn main() -> i32 {
    Gate.forged_exit(42);
    0
}
```

## Exact Observed vs Expected Output
Command run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Expected**: Either `FunctionBuilder` / `build_impl` rejects a non-`unsafe` bodyless foreign-ABI declaration, OR `commit_to_fcu` unconditionally marks bodyless foreign-ABI declarations `DeclFlags::IS_UNSAFE` so `Gate.forged_exit(42)` fails `luna check` with `calling unsafe function requires unsafe block`.
- **Actual**: **`CHECK=0 | O0=42 | O2=42`** (process invokes libc `exit(42)` directly from 100%-safe `main()`!).

## Recommended Fix
1. In `compiler/comptime_vm/src/synth.rs` (`stage_impl`, `stage_function`, and `commit_to_fcu`), enforce the same invariant as source-level `extern` declarations: any bodyless function/method with a foreign ABI (`m.abi.is_some() && m.body_source.is_none()`) MUST either be rejected if `!m.is_unsafe`, or unconditionally receive `DeclFlags::IS_UNSAFE` (and wrap its function signature term in `TermKey::UnsafeFunction`).
2. Also reject non-FFI-safe parameter/return types on foreign-ABI synthesized functions (matching Issue `0042`), and enforce the same check in `library/meta/definitions/functions.fl` (`FunctionBuilder.validate()`).

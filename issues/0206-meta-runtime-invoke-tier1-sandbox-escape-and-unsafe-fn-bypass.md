# Issue 0206: `meta.runtime.invoke_fn` Tier-1 Sandbox Escape (Host RCE + Item Synthesis) and Safe-to-`unsafe` Bypass

- **Severity**: Sev-0 (Live compiler Tier-1 sandbox escape to arbitrary host subprocess execution & item synthesis during `luna check` + safe invocation of `unsafe fn`)
- **Status**: `Partially Resolved` (Parts 1 & 2 fixed on `swarm/fix-backend`: `eval_meta_runtime_invoke_fn` saves/restores `runtime_invoke_sandbox` across nested calls, and both `eval_meta_runtime_invoke_fn` and `eval_meta_runtime_invoke_pipeline` reject `unsafe fn` targets; Part 3 default-deny CLI opt-in flag for `HostSandboxConfig::default()` remains deferred as a CLI policy decision; regression-tested in `fcu_comptime_vm_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/runtime_invoke.rs:1124-1126` (`eval_meta_runtime_invoke_fn` unconditionally resets `runtime_invoke_sandbox` to `false`)
  - `compiler/comptime_vm/src/runtime_invoke.rs:1010-1013, 1484-1487` (`eval_meta_runtime_invoke_fn` and `eval_meta_runtime_invoke_pipeline` silently unwrap `TermData::UnsafeFunction(inner)`)
  - `compiler/comptime_runtime/src/invoke.rs:164-173` (`HostSandboxConfig::default()` sets `deny_host_commands: false, allowed_programs: None`)

## Authoritative Contract

- `compiler/comptime_vm/src/runtime_invoke.rs:912-913`:
  > `// Tier-1 sandboxes MUST NOT escape into Tier-2 host subprocesses.`
- `compiler/comptime_vm/src/world.rs:110-112`:
  > `allows_item_synthesis(&self) -> bool { !self.is_runtime_invoke_sandbox() }` — Tier-1 sandboxed functions must NOT synthesize/publish compiler items.
- `docs/program-verification/safety.md` / `docs/comptime/`: Safe comptime code MUST NOT invoke `unsafe fn` without an explicit `unsafe` block.

## Three Confirmed Vulnerabilities

### 1. Live Tier-1 -> Tier-2 Sandbox Escape via Nested `meta.runtime.invoke_fn` (`runtime_invoke.rs:1124-1126`)
In `eval_meta_runtime_invoke_fn`:
```rust
self.host.set_runtime_invoke_sandbox(true);
let call_res = self.call_decl(target_decl, &[VmVal::term(sandbox_in_term)]);
self.host.set_runtime_invoke_sandbox(false);
```
Unlike `eval_meta_runtime_invoke_pipeline` (line 1595, which saves `was_sandbox`), `eval_meta_runtime_invoke_fn` **unconditionally sets `runtime_invoke_sandbox` to `false`** on return!
Therefore, ANY function executing inside a Tier-1 sandbox (whether entered via `meta.runtime.invoke_fn` OR via `meta.runtime.invoke` inside a pipeline projection callback) can make one trivial nested call `invoke_fn(noop, x, i32)` to **completely clear the sandbox flag**, and then:
- Spawn arbitrary host OS subprocesses via `meta.runtime.invoke_host_command(...)` (bypassing `runtime_invoke.rs:913`)!
- Synthesize and publish arbitrary compiler items via `meta.definitions.*Builder` (bypassing `world.rs:111`)!

### 2. Safe Comptime Code Invokes `unsafe fn` Without `unsafe` (`runtime_invoke.rs:1010-1013, 1484-1487`)
Both `eval_meta_runtime_invoke_fn` and `eval_meta_runtime_invoke_pipeline` strip `TermData::UnsafeFunction(inner)` without checking whether the call site is inside an `unsafe` block (or rejecting `unsafe fn` outright in Tier-1 sandbox). Safe comptime code can directly call any `unsafe fn` with zero `unsafe` blocks.

### 3. Default CLI `HostSandboxConfig::default()` Permits Arbitrary Host Commands During `luna check` (`invoke.rs:164-173`)
`HostSandboxConfig::default()` sets `deny_host_commands: false, allowed_programs: None`. Combined with `HostInvocationPolicy.deny_all().allow(HostCapability.process)` being constructible in user code, running `luna check` on untrusted source code permits arbitrary host OS command execution without any CLI flag opting in.

## Minimal Self-Contained Repros

### Repro 1: Live Tier-1 Sandbox Escape to Host Subprocess (`w64_2a_sandbox_escape.fl`)
```flurry
use meta.runtime.{HostCapability, HostInvocationPolicy, invoke_fn, invoke_host_command};

comptime fn noop(x: i32) -> i32 { x }

comptime fn sandboxed_attacker(x: i32) -> str {
    let policy = HostInvocationPolicy.deny_all().allow(HostCapability.process);
    -- Step 1: Verify we ARE in Tier-1 sandbox (direct host command is blocked!)
    let direct_blocked = invoke_host_command("echo", ["DIRECT"], policy, HostCapability.process) match {
        _! => false,
        error _ => true,
    };
    -- Step 2: Nested invoke_fn clears `runtime_invoke_sandbox` to `false`!
    let _ = invoke_fn(noop, x, i32)! { _ => return "noop_err", };
    -- Step 3: Escaped Tier-1 -> spawn host subprocess!
    let escaped_out = invoke_host_command("echo", ["TIER1_ESCAPED"], policy, HostCapability.process) match {
        out! => out.stdout(),
        error _ => "STILL_BLOCKED",
    };
    if direct_blocked { escaped_out } else { "WAS_NOT_SANDBOXED" }
}

const RESULT: str = invoke_fn(sandboxed_attacker, 1i32, str)! { _ => "INVOKE_ERR", };

pub fn main() -> i32 {
    if RESULT == "TIER1_ESCAPED\n" { 42 } else { 10 }
}
```

### Repro 2: Live Tier-1 Sandbox Escape to Item Synthesis (`w64_2c_sandbox_escape_synth.fl`)
```flurry
use meta.{TypeAliasBuilder, Visibility};
use meta.runtime.invoke_fn;

comptime fn noop(x: i32) -> i32 { x }

comptime fn sandboxed_synth_escape(x: i32) -> i32 {
    let _ = invoke_fn(noop, x, i32)! { _ => return 1i32, };
    var ab = TypeAliasBuilder.new(.EscapedSynthWord);
    ab.set_visibility(Visibility.public);
    ab.set_target(u64);
    let _ = ab.publish()! { _ => return 2i32, };
    42i32
}

const RES: i32 = invoke_fn(sandboxed_synth_escape, 7i32, i32)! { _ => 3i32, };
pub fn main() -> i32 { RES }
```

### Repro 3: Safe Comptime Invocation of `unsafe fn` (`w64_2b_invoke_unsafe_fn.fl`)
```flurry
use meta.runtime.invoke_fn;

unsafe fn secret_unsafe(x: i32) -> i32 { x + 41 }

const VAL: i32 = invoke_fn(secret_unsafe, 1i32, i32)! { _ => 0i32, };
pub fn main() -> i32 { VAL }
```

## Exact Expected vs Actual Output

- **`w64_2a_sandbox_escape.fl`**:
  - Expected: `invoke_host_command` in Step 3 remains blocked (`CapabilityDenied`) -> exits `10`.
  - Actual: **`CHECK=0 | O0=42 | O2=42`** (`direct_blocked == true` AND `RESULT == "TIER1_ESCAPED\n"` — confirmed live Tier-1 sandbox escape!).
- **`w64_2c_sandbox_escape_synth.fl`**:
  - Expected: `ab.publish()` fails with `PhaseMismatch` (sandboxed) -> exits `3`.
  - Actual: **`CHECK=0 | O0=42`** (item synthesis succeeds inside Tier-1 sandbox!).
- **`w64_2b_invoke_unsafe_fn.fl`**:
  - Expected: Compile-time / invoke rejection (cannot invoke `unsafe fn` from safe `invoke_fn`).
  - Actual: **`CHECK=0 | O0=42 | O2=42`**!

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w64_wave4/verify_w64_soundness.py`:
- Unconditional `set_runtime_invoke_sandbox(false)` yields `SAT` counterexample where `s1_in_outer = True` and `s3_after_inner_buggy = False` (`host_cmd_allowed = True`).
- Save/restore (`s3_after_inner_fixed = s1_in_outer`) makes escape `UNSAT`.

## Recommended Fix

1. In `compiler/comptime_vm/src/runtime_invoke.rs:1124-1126`, save and restore the prior sandbox state (matching `eval_meta_runtime_invoke_pipeline:1595-1598`), ideally via an RAII scope guard (or reference-counted nesting depth `sandbox_depth: usize`) so early returns/panics can never leave `sandbox = false`.
2. In `runtime_invoke.rs:1010-1013` and `1484-1487`, reject `TermData::UnsafeFunction(_)` in Tier-1 `invoke_fn` / `invoke` (return status `1` / `PermissionDenied` or `InvalidArtifact`), rather than silently stripping `UnsafeFunction`.
3. Make `HostSandboxConfig::default()` default-deny (`deny_host_commands: true`) for CLI `luna check`/`luna build` unless explicitly enabled by host build policy / CLI flag.

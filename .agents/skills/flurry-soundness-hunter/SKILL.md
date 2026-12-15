---
name: flurry-soundness-hunter
description: >-
  Continuously hunt deep soundness bugs, type-rule gaps, ABI/codegen
  mismatches, optimizer (-O0 vs -O2) miscompilations, and verification bypasses
  in the Flurry compiler (`luna`) and built-in packages (`library/`) using
  white-box code audit, Z3 formal modeling, and minimized adversarial repros.
  Use when auditing Flurry soundness, running continuous bug-hunting waves,
  probing recent fixes for second-order bypasses, filing minimized issues in
  `issues/`, or drafting Simplified Chinese language-semantic design reviews in
  `tmp/flurry-design-review/`.
---

# Flurry Soundness Hunter (`flurry-soundness-hunter`)

Deep, iterative soundness auditing workflow for the Flurry compiler (`compiler/`) and six built-in packages (`library/`). Combines **white-box pass auditing**, **Z3 formal modeling**, and **minimized native `-O0` vs `-O2` adversarial testing** to produce high-signal, zero-duplicate issues in `issues/` and Simplified Chinese semantic design reviews in `tmp/flurry-design-review/`.

For detailed bug-class checklists and Z3 modeling patterns, see [references/hunting-playbook.md](references/hunting-playbook.md). For exact issue and design-review templates, see [references/issue-and-dr-templates.md](references/issue-and-dr-templates.md).

---

## 1. Core Boundaries & Authority Rules

1. **Read-only on implementation; write only audit artifacts**:
   - Do **NOT** edit `compiler/` or `library/` to fix bugs during a hunting session (unless explicitly asked to switch to fixing).
   - Write minimized repros, Z3 proofs, and wave logs under `tmp/formals/<session>/<wave>/`.
   - Write verified bug reports to `issues/0XXX-<kebab-slug>.md`.
   - Write genuine language-semantic gaps/contradictions in **Simplified Chinese (简体中文)** to `tmp/flurry-design-review/DR-00XX-<kebab-slug>.md` and register them in `tmp/flurry-design-review/INDEX.md`.
2. **Normative semantic authority** (per `AGENTS.md` §1):
   - Precedence: author confirmations > `docs/` > confirmed conclusions in `history/`.
   - **Never** treat `flurry_tutorial/`, `proposal_trace/`, `prompt.fl`, `OLD-2024/`, or current compiler code as semantic authority.
3. **Never file speculative or unverified issues**:
   - Every issue must have a **live, minimized, self-contained `.fl` repro** verified on the current `luna` snapshot, showing concrete failure (false `luna check` accept, ICE / LLVM verifier crash, wrong runtime exit code, `-O0` vs `-O2` divergence, or C ABI assembly mismatch against `cc -O2 -S`).

---

## 2. Build & Test Harness Discipline

Follow the repository harness strictly:

- **NEVER invoke bare `cargo`**.
- **Use a private pre-built driver snapshot** so live edits or concurrent builds never corrupt `.flimg` caches:
  - In a `/swarm` session, the coordinator builds the snapshot; the hunter **never** runs Cargo.
  - In a standalone session, build a fresh snapshot once per baseline commit (destination path must not already exist):
    ```bash
    LUNA_SKIP_AUTO_FMT=1 python3 -B development/build_host_driver.py \
      tmp/formals/deep-audit/luna-s1-<tag>
    ln -sfn luna-s1-<tag> tmp/formals/deep-audit/luna-current
    rm -rf tmp/formals/deep-audit/library-s1-<tag>
    cp -a library tmp/formals/deep-audit/library-s1-<tag>
    ```
- **Always pass explicit `--sysroot` and an isolated `--cache-dir`** under `tmp/formals/` (never pollute `/tmp` with uncleaned `.flimg` caches):
  ```bash
  LUNA=tmp/formals/deep-audit/luna-current
  SYSROOT=tmp/formals/deep-audit/library-s1-<tag>
  CACHE=tmp/formals/deep-audit/cache-<tag>

  "$LUNA" check repro.fl --sysroot "$SYSROOT" --cache-dir "$CACHE"
  "$LUNA" build repro.fl -o repro_o0 --opt-level 0 --sysroot "$SYSROOT" --cache-dir "$CACHE"
  "$LUNA" build repro.fl -o repro_o2 --opt-level 2 --sysroot "$SYSROOT" --cache-dir "$CACHE"
  ```
- **Always compare both `-O0` and `-O2`**, plus a clean control case (e.g. verifying an identical valid program returns the expected exit code, or comparing `--emit llvm-ir` / `cc -O2 -S` for LLVM attribute & C ABI bugs).

---

## 3. Per-Wave Workflow (3–5 Net-New Verified Issues per Wave)

Execute each wave in order:

### Step 1: Rotate Target Subsystems & Check Recent Fixes
- Pick 3–4 distinct subsystems so consecutive waves do not camp on one file:
  1. **Elaboration & Type System** (`compiler/fcu_elab/`, `compiler/fcu_tyres/`, `compiler/fcu_ptc/`)
  2. **Static Verifiers** (`compiler/fcu_verify/`: `affine_cleanup`, `memory_effects`, `flow_behavior`, `arith_prover`, `scc`, `provider`)
  3. **IIR, Effects, Pattern DAG, LLVM & C ABI** (`compiler/fcu_iir/`: `lower`, `inline_effects`, `match_dag_emit`, `scan_loop_emit`, `digit_chunk_emit`, `llvm_emit`, `c_abi`, `verify`)
  4. **Comptime VM & Reflection** (`compiler/comptime_vm/`, `compiler/comptime_runtime/`)
  5. **Built-in & Standard Library Safe/Unsafe Boundaries** (`library/builtin/`, `library/std/`, `library/meta/`)
- Whenever new commits land on `dev`, inspect `git log -n 10 --stat` and run **second-order probes** on recently fixed code paths (boundary arities, nested containers, diverging branches, mixed generic/runtime-env parameters).

### Step 2: White-Box Seam Audit + Z3 Formal Proof
- Read the actual pass implementation and compare its handled cases against the full domain of `TermData`, `ExprView`, `PatView`, `DeclKind`, and control-flow edges.
- Formalize each candidate soundness gap in Z3 (`python3` with `z3` or `/usr/bin/z3`) inside `tmp/formals/deep-audit/<round>/w<N>/verify_w<N>_soundness.py`:
  - Prove **SAT** for a concrete violation of the language invariant (or **UNSAT** when proving two documented language rules are mutually incompatible for a Design Review).
  - Translate the Z3 counterexample directly into a minimal `.fl` repro.

### Step 3: Minimize & Reproduce Live (`check` + `-O0` + `-O2`)
- Strip every repro down to the smallest self-contained `.fl` file (typically 6–40 lines, zero dependencies outside sysroot).
- Capture exact exit codes and diagnostics:
  - `check_rc` + diagnostic codes (`E2271`, `E7302`, `E7408`, etc.)
  - `build_o0_rc`, `run_o0_rc`
  - `build_o2_rc`, `run_o2_rc`
  - Control-case output proving the bug is isolated and deterministic.
- Never extrapolate a bug that does not actually trigger on `luna-current`.

### Step 4: Mandatory Pre-Filing Deduplication Gate
Before assigning an issue number or creating a file:
1. Check the latest sequential IDs:
   ```bash
   ls issues/0*.md | tail -n 10
   cat tmp/flurry-design-review/INDEX.md
   ```
2. Search existing issues and DRs for the target compiler function, diagnostic code, type, or stdlib API:
   ```bash
   grep -il '<symbol_or_function_or_api>' issues/*.md tmp/flurry-design-review/*.md
   ```
3. **Drop pure duplicates**. If a finding extends an existing open issue to a genuinely distinct code path or mechanism, keep it and add `- **Related**: ...` explaining the exact net-new scope.

### Step 5: File Issue vs Design Review
- **Implementation violates `docs/` or `AGENTS.md` §5** → file `issues/0XXX-<kebab-slug>.md` using [references/issue-and-dr-templates.md](references/issue-and-dr-templates.md).
- **Genuine spec gap, contradiction between two `docs/`, or semantic tradeoff needing author decision** → file Simplified Chinese `tmp/flurry-design-review/DR-00XX-<kebab-slug>.md`, append it to `tmp/flurry-design-review/INDEX.md`, and cross-link from any related issue(s).
- Never mutate language semantics on your own to paper over a conflict.

### Step 6: Verify Wave Z3 Suite & Report
- Run the wave's Z3 script (`python3 verify_w<N>_soundness.py`) and confirm every proof passes.
- Emit a concise wave report listing each filed issue/DR with:
  - File path, severity (`Sev-0` / `Sev-1` / `Sev-2`), exact `file:line`, 1-line mechanism, and `O0`/`O2` evidence.
- In continuous mode (e.g., `/swarm` or `/goal`), immediately advance to Wave `N+1`.

---

## 4. Severity Classification

| Level | Criteria |
| --- | --- |
| **Sev-0** | Safe-code memory unsafety (null/dangling deref, UAF, double-drop/double-free, OOB stack/heap read/write, pointer forgery/transmute, type confusion, data race/deadlock), `Linear` duplication/abandonment, `unsafe` boundary bypass, `assumes`/`ensures`/overflow elision (`ex falso`), silent wrong codegen or `-O0` vs `-O2` UB divergence, compiler crash (`SIGSEGV`/ICE/LLVM verifier failure on valid or check-passing code). |
| **Sev-1** | Purity (`P4`/`P5`) or `willreturn` breach, `comptime` vs runtime semantic parity mismatch, visibility/privacy bypass without direct memory corruption, wrong error-row/effect-row handling without crash, accepted invalid concrete types (`ANY_TYPE` leak). |
| **Sev-2** | Diagnostic quality, missing error recovery, confusing secondary errors, or non-soundness ergonomics/test-hygiene issues. |

---

## 5. Additional Resources

- High-yield compiler & stdlib attack-surface checklists, recurring structural bug patterns, and Z3 modeling idioms: [references/hunting-playbook.md](references/hunting-playbook.md)
- Exact Markdown templates for `issues/0XXX-*.md`, Simplified Chinese `tmp/flurry-design-review/DR-00XX-*.md`, and Z3 proof scripts: [references/issue-and-dr-templates.md](references/issue-and-dr-templates.md)

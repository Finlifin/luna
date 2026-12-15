# Issue & Design Review Templates

Use these exact structures so downstream fixers (`astra` or developers) and the language author have every fact needed to reproduce, verify, and fix without guesswork.

---

## 1. Issue Report Template (`issues/0XXX-<kebab-slug>.md`)

```markdown
# Issue 0XXX: <Concise Title Naming Subsystem, Mechanism, and Impact>

- **Severity**: **Sev-0** / **Sev-1** / **Sev-2** (<1-line impact summary>)
- **Status**: Open on `luna-s1-<tag>` (`dev@<short-sha>`)
- **Related**: <Optional: link overlapping/adjacent issues and state what is net-new>
- **Affected Subsystem**:
  - `compiler/<crate>/src/<file>.rs:<start>-<end>` (<exact function & defect>)
  - `library/<pkg>/<file>.fl:<start>-<end>` (<if applicable>)

## Authoritative `docs/` Citations

- `docs/<path>.md` (§<section> / lines): <exact normative rule violated>.
- `AGENTS.md` §5: <if a core semantic boundary is involved>.

## Minimal Self-Contained Repro

Saved at `tmp/formals/deep-audit/<round>/w<N>/<file>.fl`:

```flurry
-- 6-40 lines, zero deps outside sysroot
fn main() -> i32 {
    ...
}
```

(Add Repro B / Control case if needed to isolate multiple triggers or `-O0` vs `-O2` divergence.)

## Exact Expected vs Actual

Verified on `tmp/formals/deep-audit/luna-s1-<tag> --sysroot tmp/formals/deep-audit/library-s1-<tag>`:
- **Expected**: `luna check` rejects with `EXXXX` (or native binary exits `<expected>` at both `-O0` and `-O2`).
- **Actual**: `check_rc=<rc>`, `O0=<rc> | O2=<rc>` (control case: `<rc>`), plus key diagnostic/LLVM IR snippet if relevant.

## Formal Z3 Proof

Verified in `tmp/formals/deep-audit/<round>/w<N>/verify_w<N>_soundness.py::<proof_fn>`:
- Verdict: **`SAT`** — counterexample `<model summary>`.

## Root Cause Analysis

Quote the exact buggy lines in `compiler/...` or `library/...` and explain step-by-step how the invariant breaks.

## Recommended Fix

Describe the **general** architectural fix (no test-specific hacks or special cases) and list the positive + negative regression cases that must pass after fixing.
```

---

## 2. Design Review Template (`tmp/flurry-design-review/DR-00XX-<kebab-slug>.md`)

**MUST be written in Simplified Chinese (简体中文)**, and **MUST** also add a row to `tmp/flurry-design-review/INDEX.md`.

```markdown
# DR-00XX：<简明中文标题>

- **状态**：待作者评审（Open）
- **关联 Issue**：`issues/0XXX-...md`（如适用）
- **涉及文档**：
  - `docs/<path_a>.md`（具体章节与行号）
  - `docs/<path_b>.md`（具体章节与行号）
- **涉及实现**：`compiler/...` / `library/...`

## 1. 问题描述与语义冲突

清楚说明两份正式文档之间或文档与既有契约之间的真实语义空缺／冲突，以及它在具体 Flurry 程序上触发的矛盾行为。

## 2. 最小反例与形式化证明

给出最小 `.fl` 反例代码，以及 Z3 不可满足证明结果（`UNSAT` 证明路径与核心公理，说明在现行规则下无法同时满足全部公理）。

## 3. 候选设计方案对比

| 方案 | 语义规则 | 优点 | 代价／破坏性影响 |
| --- | --- | --- | --- |
| 方案 A（推荐） | ... | ... | ... |
| 方案 B | ... | ... | ... |

## 4. 需要作者拍板的最小决策

用 1–3 条清晰的是/非或单选题列出需要作者决定的最小语义选择。
```

---

## 3. Z3 Wave Proof Script Skeleton (`verify_w<N>_soundness.py`)

```python
#!/usr/bin/env python3
"""Formal Z3 soundness proofs for Wave <N> (Issues 0XXX-0YYY)."""
from z3 import Bool, Int, And, Or, Not, Implies, Solver, sat, unsat


def proof_0xxx_example():
    s = Solver()
    # Model pass behavior vs authoritative spec invariant
    pass_accepts = Bool("pass_accepts")
    spec_safe = Bool("spec_safe")
    s.add(pass_accepts, Not(spec_safe))
    res = s.check()
    assert res == sat, f"Expected SAT counterexample, got {res}"
    print("[PASS] proof_0xxx_example: SAT ->", s.model())


if __name__ == "__main__":
    proof_0xxx_example()
    print("ALL WAVE <N> Z3 PROOFS PASSED.")
```

# Flurry Soundness Hunting Playbook

Distilled high-yield structural bug patterns, subsystem checklists, and formal modeling idioms from 88+ audit waves on `luna` and `library/`.

---

## 1. Seven Highest-Yield Structural Bug Patterns

When reading any Rust pass in `compiler/`, systematically test these seven structural failure modes:

### Pattern 1: Shallow vs. Recursive Type & Place Predicates
Passes frequently check only the outermost `TermData` or depth-1/depth-2 projections:
- **Sum/niche tag checks**: Does a predicate check `DeclKind::Enum | SyntheticEnum` while forgetting `TermData::Optional` (`?T`) and `TermData::ErrorResult` (`!E T`)? Does it check only the top-level local instead of structs, tuples, arrays, and containers transitively containing enums/optionals?
- **Nested field depth limits**: Does `affine_cleanup` / `memory_effects` / `lower` hardcode `steps[0]` and `steps[1]` (breaking at depth >= 3 on locals `o.a.b.c` or depth >= 2 on rvalue temporaries `make().a.b`)?
- **C ABI flattening**: Does `classify_c_abi_type` flatten only top-level `Union` while misclassifying a `Union` nested inside a `Struct` or outer `Union`?

### Pattern 2: Omitted Embedded Subexpressions in Tree Walkers
Every pass that walks `BodyIr` expressions must walk **all** expression-bearing children. High-risk blind spots:
- Embedded pattern expressions: `PatView::Then` (`pat and expr is subpat`), `PatView::Guard` (including nested guards inside struct/enum/tuple patterns), `PatView::Or` alternatives, `LetPattern` guards & `else` blocks.
- Implicit destructors (`Drop.drop(*self)`) triggered at block exit, reassignment, overwrite (`WritePtr`), expression-statement temporary discard, and early exit (`return`/`break`/`continue`/continuation abort).
- Closures, `defer`, `EffectHandle` arms (especially diverging arms and guards), `ErrorHandle` before/after `catch` arms, and `inline for` / `when` / `match` scrutinees.

Verify every consumer of local/effect summaries (`scan_expr_locals`, `inline_effects` walkers, `fcu_iir::verify::walk_scopes`, `affine_cleanup`, `memory_effects`, `flow_behavior`, occurrence-typing invalidation) against these nodes.

### Pattern 3: Control-Flow State Cloning & Ordering Seams
Look for places where abstract state (`InitState`, `TwoGraphState`, `ArithEnv`, `wild_drop_flg`, `DropFlag`) is cloned too early, merged without invalidations, or never reset:
- `LetPattern`: cloning `otherwise_state` before evaluating `bind_pattern_deps` or `guard` (drops mutations/invalidations performed by a failing guard).
- `Match` / `Or` patterns: sharing `arm_wild_list` or view caches across `Or` alternatives or failing guards without resetting flags/caches.
- `Break` / `Continue` / diverging `EffectHandle` arm: setting `diverged = true` and discarding kills, layout invalidations, or outer-local moves performed before the jump; nested labeled `continue` bypassing outer loop invariant/measure checks.
- Closure capture scoping: pushing capture bindings into scope *after* checking the closure body (letting early `return` skip `Drop`/`Linear` checks) or checking only fallthrough state for one-shot classification (missing moves in diverging branches).
- Implicit `Drop`: forgetting `havoc_address_taken(env)` in `flow_behavior` or `invalidate_mutable_aliases_and_effects()` in occurrence typing.

### Pattern 4: Missing Checks on `None`, `ANY_TYPE`, `Never`, or Fallback Branches
Whenever an elaboration or verification pass has an `if let Some(...)` guard or fallback branch, check what happens on the `None` / fallback path:
- `elab.expected_return_ty == None` (top-level `const`/`static`, unannotated closures) skipping `E2241` for `!`/`?` and skipping `Return` unification.
- `TermId::ANY_TYPE` / `term_contains_any` skipping type unification or allowing non-`IntoIterator` fallbacks.
- `emit_const_term_val` / `llvm_emit` falling through to `const_null` or `void` + `unreachable` on unhandled `TermData` or `Never`-typed closure bodies.
- Precondition/Boolean refiner flattening (`Or`/`And`) short-circuiting and proving arbitrary `T: Copy` or `ex falso`.

### Pattern 5: Optimizer-Exposed UB (`-O0` vs `-O2`) & LLVM Attribute Lies
Compare `--emit llvm-ir` and native exit codes at `--opt-level 0` vs `--opt-level 2`:
- False `readonly` / `writeonly` / `memory(none)` / `noalias` / `willreturn` attributes when implicit `Drop`, `WritePtr` overwrite, `sret`/`byval`, or drop-cycle / generic-trait recursion executes.
- Unchecked LLVM `fptosi`/`fptoui`, `sdiv`/`udiv`/`shl`/`lshr`/`ashr`, `BitVec<0>` clamping (`bit_w.max(1)`), SIMD lane ops, or `^attrs.packed.bit` GEP/zext mismatches.
- `assumes` / `ensures` / checked integer overflow elided by stale `ArithEnv` or float-cast linear-expression leakage.

### Pattern 6: Syntax, Visibility, & Protocol Conflations
- `hir_repr` or parser collapsing distinct syntactic forms (`Application` `.name = expr` vs `ExtendedApplication` `{ name: expr }`, `union` struct patterns skipping `E2272`).
- Visibility (`E2271`) checked on field projection/literals but omitted on inherent static/receiver methods, `VariantPatternView` struct payloads, or `meta.structs` helpers.
- `const`/`static` declarations permitting `Linear` types (allowing unlimited duplication or silent abandonment).
- `comptime_vm` vs runtime parity gaps (`.as(T)` truncating/float/bool/char casts, IEEE rounding/FMA/min/max, `Type.kind` classification).

### Pattern 7: `library/` (`builtin` & `std`) Safe/Unsafe & Concurrency Invariants
In Flurry, `*T` is safely dereferenceable AND writable without `unsafe`, so Rust-style safe raw-pointer helpers are often Sev-0 bugs:
- Safe `as_ptr` / `ptr` / `as_ptr_range` returning NULL, uninitialized, one-past-the-end, or `.rodata` `*T`.
- Safe mutators (`Slice`, `Array`, `Vec`, `VecDeque`, `HashMap`, `PathBuf`, `String`) omitting `kill(...)` outcomes or exposing writable `*Vec<u8>` breaking UTF-8 invariants.
- Public internal scratch APIs (`VariadicArrayBuffer`, `CursorAllocator.reset`, `RawBlock`, `IoSliceMut`) missing `unsafe`.
- Lock-free / atomic state machines (`Barrier`, `Future`, `OnceLock`, `Mutex`, `RwLock`, `Arc`, `Channel`) raced under 4+ threads (verify with short deterministic multi-threaded stress repros under `timeout`).

---

## 2. Second-Order Probing of Recent Fixes

Whenever new fixes merge onto `dev`, run `git show <commit>` and test the **adjacent seams** the patch did not cover:
1. **Did the fix handle only one AST/IR entry point?** (e.g., fixed `WritePtr` enum invalidation → probe `AssignLocal`, `AssignPlace`, direct/indirect/`DynCall`, `EffectHandle` arm kills, slice mutators).
2. **Did the fix assume homogeneous inputs?** (e.g., fixed carried runtime-env holes → probe mixing an outer env-carried `quote` param with a fresh local `quote` param to check slot ordering).
3. **Did the fix handle only depth 1 or non-diverging paths?** (e.g., fixed match-guard fallthrough → probe mutating bitwise-copied bindings via `.ref` in failing guards, or diverging `if` branches inside closures).
4. **Did the fix add a special case that breaks when wrapped?** (e.g., wrap the target type in a `struct`, `newtype`, `Tuple`, `Array`, `?T`, `!E T`, or generic function parameter `T`).

---

## 3. Z3 Formal Modeling Idioms

Keep one self-contained Python Z3 script per wave (`verify_w<N>_soundness.py`) with one function per issue (`proof_0XXX_<slug>()`):

- **For compiler soundness bugs (expect `SAT`)**:
  - Model the pass's *actual* condition (`pass_accepts` / `pass_elides_check` / `slot_mapping`) alongside the *spec* safety condition (`spec_requires_reject` / `no_double_drop` / `type_matches`).
  - Assert `pass_accepts ∧ ¬spec_safe` and verify `s.check() == sat`, printing the concrete counterexample model.
- **For semantic contradictions in Design Reviews (expect `UNSAT`)**:
  - Encode Axiom A (citing `docs/path_a.md`) and Axiom B (citing `docs/path_b.md`) over a concrete witness program.
  - Assert `Axiom_A ∧ Axiom_B` and verify `s.check() == unsat` (plus verify each axiom alone is `sat` so the encoding is non-vacuous!).
- **Exit code discipline**: return exit code `0` only if every proof in the wave produces its expected `sat`/`unsat` verdict.

---

## 4. C ABI Verification Idiom

For C ABI issues (`compiler/fcu_iir/src/c_abi.rs`), compare Flurry's lowered LLVM IR (`--emit llvm-ir`) directly against GCC/Clang ground truth:
```bash
cc -O2 -S -o - test.c   # SysV AMD64 ground truth (rdi/rsi vs xmm0/xmm1 vs sret)
"$LUNA" build test.fl --emit llvm-ir --sysroot "$SYSROOT" --cache-dir "$CACHE"
```
Verify both calling conventions (parameter passing + return register class) and struct/union alignment/padding against C `sizeof`/`offsetof`.

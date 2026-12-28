---
name: flurry-tutorial-writer
description: >-
  Write, plan, and review chapters of the bilingual Flurry programming language tutorial
  (`tutorial/` English primary + `i18n/zh-CN/tutorial/` 1-to-1 Simplified Chinese).
  Use whenever authoring, updating, or auditing tutorial chapters. Enforces the 5-layer
  mental-model hierarchy (L0-L4), real corpus-grounded idioms and `std`/`builtin` APIs,
  strict adherence to `docs/` and `library/`, and neutral engineering prose.
---

# Flurry Tutorial Writer (`flurry-tutorial-writer`)

This skill governs authoring and maintaining Flurry's official 32-chapter bilingual tutorial (`tutorial/` English primary, `i18n/zh-CN/tutorial/` 1-to-1 Simplified Chinese mirror).

## 1. Pedagogical Philosophy & Five Editorial Principles

1. **Five-Layer Mental Model Hierarchy (`L0` -> `L4`)**:
   - **L0 (Ch 01–07)**: Everyday syntax, data modeling, postfix control flow, native `?T`/`!E T`, core collections (`Array`/`Slice`/`Vec`/`str`/`String`), parameters/methods, and source-level modules/tests.
   - **L1 (Ch 08–14)**: Value semantics (`Once`/`Copy`/`Clone`/`Drop`), pointers/aliasing/reachability, progressive `outcomes` Stage 1 (`MemoryView`), runtime purity (`P0`–`P5`), `BitVec<N>` bit-level patterns, `unsafe`/`union`/C FFI, and host I/O + formatting capstone.
   - **L2 (Ch 15–20)**: `where` generics, `derive` -> `impl` -> `trait` workflow, specialization & coherence, closures (`%c fn`) & `dyn Trait`, runtime-dependent `quote` allocators (`DefaultAllocator`, `DecideAllocErr`, `deliver_alloc`), and allocator-aware container capstone (`outcomes` Stage 2).
   - **L3 (Ch 21–26)**: Full-stack programmability — `comptime` staging & value-ref `self`, normal-form heads & branch refinement, `^attrs.*` + `Type.repr_of` + pluggable `derive fn`, two-phase traits (`^attrs.comptime_phase` + `comptime impl`) & `case` views, CMTT (`'(...)`/`~<...>`), and frontend macros (`define` / `@define_macro1` / `@define_macro2`).
   - **L4 (Ch 27–32)**: Algebraic effects (`effect`/`#`/`# { ... }`/`.use`), zero-overhead `direct_passing` & `inline effect`, delimited continuations & structured async, progressive verification (`outcomes` Stage 3: `safe`/`unsafe`/`verified`, `requires`/`ensures`/`decreases`/`assumes`), pipeline projection & intrinsics, and architecture patterns + builtin/stdlib index.

2. **Grounded in Real Flurry & Real Standard Library**:
   - Prioritize idioms that dominate real Flurry codebases (`return ... while cond;`, `let ... else`, `.ref`/`.*`, `{ k: v }`, `?`/`!`, `derive`, `Vec`/`Slice`/`Array`/`String`/`str`, `std.mem` allocators, `outcomes`).
   - Use small, self-contained, realistic engineering examples tailored to each chapter's concept (e.g., UTF-8 decoding, log/CSV parsing, ring buffers/slabs, format validation, mini state-machine compilation, swappable effect handlers). Never string artificial multi-hundred-chapter soap operas across unrelated chapters.
   - Do **not** couple language chapters to unstable `luna` CLI subcommands or flags while the CLI migrates to `compiler-neo`.

3. **Five Editorial Principles (Mandatory)**:
   - **Zero defensive phrasing**: Never hedge, apologize, or argue with imaginary critics.
   - **Zero language bashing**: State Flurry's design and trade-offs directly and neutrally; never mock or disparage C, C++, Rust, Zig, Go, Lean, or any other language.
   - **Accessible engineering prose**: Introduce formal concepts through concrete behavior and code first; name formal terms briefly when useful, never drown readers in PLT jargon walls.
   - **Bilingual 1-to-1 parallel**: English primary in `tutorial/<file>`, 1-to-1 Simplified Chinese mirror in `i18n/zh-CN/tutorial/<file>`, with a bidirectional language switcher directly below H1:
     - EN (`tutorial/<file>`): `**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/<file>)`
     - ZH (`i18n/zh-CN/tutorial/<file>`): `**语言：** [English](../../../tutorial/<file>) · 简体中文`
   - **Honest architectural status**: Distinguish everyday usage frequency from architectural role (e.g., frontend macros represent syntax programmability in Flurry's full-stack design even though semantic `comptime` covers most everyday metaprogramming). Never fabricate syntax or semantics for unconfirmed/empty specs (such as STM `atomic` or arbitrary-width `u5`).

---

## 2. Mandatory Pre-Writing Verification (`docs/` + `library/`)

Before writing or editing any chapter, verify every syntax form and library API against `docs/grammar/syntax`, the relevant `docs/<topic>.md` files, and `library/`:

- **Comments**: `--` line comments (never `//`); `{- ... -}` block comments.
- **Semicolons**: Omit `;` after a closing `}` statement/definition; keep `;` on other statements.
- **Infix spacing**: Binary `+ - * / % < > <= >=` require whitespace on both sides.
- **Logic**: `and`, `or`, `not` (never `&&`, `||`, `!`).
- **Pointers & views**: Postfix `.ref`, `.*`, `'view` (`'bitvec`, `'type`, `'tag_name`, `'attribute`, `'old`, `'intrinsic`), `.as(T)`. On `p: *S`, `p.field` is already `*T` (not `p.field.ref`). `let` forbids rebinding the name, not mutating through `.ref`.
- **Types**: Prefix `*T`, `?T` (`null`, `x?` propagation only — never construction), `!E T` / `![E1, E2] T` (never `Option`/`Result`/`Ok`/`Err`), `#Eff T` (qualifier order `#Eff !E T`).
- **Errors**: `enum *Err { PascalCase, }` (never `error Foo {}`); elimination `expr! { ... }` matches unwrapped payloads directly without `error` prefix (never postfix `catch {}` or `.catch(...)`); `catch` arms are valid only as leading/trailing arms inside `! { ... }`, with trailing `catch` running **only** when no ordinary arm matches.
- **Effects**: `effect op(...) -> R;` / `inline effect` / `effect enum`, `op(...)#`, `expr# { ... }`, `resume` (or `resume val`), `.use(handler)` (never `handle ... with`, `perform`).
- **Control flow**: Postfix `expr match { ... }`, `when { cond => ..., else => ... }` (no scrutinee), `if expr is pat do { ... }`, `while expr is pat do { ... }` (`do` mandatory), `while :label cond { ... }`, `break label;`, `return expr while cond;`, `do { ... }` for bare expression / multi-statement lambda blocks.
- **Generics, traits & impls**: `where` clauses on `struct`/`enum`/`trait`/`fn` declarations (never `struct Foo<T>` or `fn f<T>`); `<...>` in definitions is only for normal-form heads (`pure comptime fn Name<...> -> Type`). Supertraits use `:-` before `where`; associated types use `assoc` (never `type`); `impl` supplies type arguments (`impl Foo<T> where T`) and omits optional defaults; receivers are `self` or `*self` (never `self.ref` or `self: *Self`); optional `.name` parameters require `= default` on declarations and named `.name = val` at call sites.
- **Real `library/` APIs**: `Array<T, N>.from_repeat(val)` (not `.filled`/`.splat`), `Type.size_of(T)` / `Type.repr_of(T)` (not `meta.size_of`), `meta.type_id(T)` (not `Type.id_of`), `std.mem.DefaultAllocator.default`, `std.mem.DecideAllocErr(allocator)`, `std.mem.deliver_alloc<allocator>(res)`, `^attrs.abi(.c)`, `^attrs.comptime_phase`, `^attrs.effects.direct_passing`, `^attrs.compilation.intrinsic_enum`, `^attrs.derivation.default`.
- **Tests**: Named `test some_name { ... }` (never unnamed `test { ... }` or `test "name"`).
- **Formatting**: No raw LaTeX `$...$` in headings or ordinary prose; escape `|` inside GFM table cells and leave no stray `\|` outside tables.

---

## 3. Chapter Structure Guidelines

Keep each chapter concise and focused (target ~180–320 lines):
1. **H1 + Bilingual Preamble**: Clear title and language switcher immediately under H1.
2. **Opening Context (1–2 short paragraphs)**: State what problem this chapter solves and what mental model the reader will walk away with.
3. **Core Concepts & Progressive Examples**: Build from minimal working code to realistic idioms, showing both valid code and key rejected cases (`-- Compile-time error: ...`) where boundaries matter.
4. **Compact Summary / Key Takeaways**: Concise bullet points or small reference table (no repetitive boilerplate templates or forced cliffhangers).
5. **Navigation Footer**: Previous / Index / Next chapter links + links to authoritative `docs/` chapters.

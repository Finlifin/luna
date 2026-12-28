# Proposal 0009 — Flurry Symbol Mangling and Demangling

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0009-symbol-mangling.md)

2026-12-13 · Staged Implementation · FL3 is wired into Luna; no cross-compiler-version ABI stability is promised.

### Current Implementation Scope

- **`luna demangle [-v] [names…]`** is available and supports line-by-line standard input as well as command-line arguments.
- **FL3 coverage:** Native functions, methods, static addresses, Drop glue, lifted closures, effect handlers, and effect cleanup entries use FL3. Cross-CGU references reuse the canonical definition symbol name. Generic C-ABI callbacks remain named per monomorphized instance. Fixed exports, startup entries, and runtime library names are preserved verbatim.
- **Lifted helpers and cleanup:** Lifted helper functions are disambiguated by their parent entry, helper role, and ordinal among same-kind IIR nodes. Cleanup entries incorporate the identity of the concrete physical entry they serve.
- **Cache invalidation:** Code generation cache keys and package image (`.flimg`) format versions have been bumped; older build artifacts require a clean rebuild.
- **Conservative instantiation vs. full design goals:** The current implementation conservatively distinguishes instances by concrete type arguments and environment delivery shape, checking the full digest and content fingerprint of same-named functions before emission. Several stronger capabilities described below remain architectural targets rather than completed features: whole-program erasure proofs, complete origin and semantic configuration metadata, complete origin tracking for synthesized items, cross-artifact symbol records, and per-field collision diagnostics. Complex types currently rely on FCU structural encodings, so symbol stability under arbitrary package-graph reorderings is not yet guaranteed.

### Core Principle: Physical Link Identity vs. Logical Source Identity

**The linker locates machine code by physical entry; the debugger interprets that machine code by source instance.** A single physical entry may lawfully serve multiple distinct logical source instances when their machine-level ABI, layout, and runtime behavior are provably identical.

An FL3 link name therefore provides three things in one compact, deterministic identifier:
1. A human-readable, independently demangleable declaration path,
2. A bounded summary of common specialization arguments, and
3. A cryptographic digest that commits to the complete semantic and ABI contract.

Even when debug information is completely stripped from a binary, ordinary preserved symbols still reveal the defining source path. Erased details (such as which of two shared logical instances called an entry) are recovered only by debug information—and only when verifiable evidence supports that attribution.

#### Illustrative Example (`demo.math.bump`)

Consider a function defined in `src/math.fl` of package `demo`:

```flurry
pub fn bump(x: u32) -> u32 {
    let y = x +% 1u32;
    y
}
```

| Observation Point | Value in the Section 3 Test Vector |
|---|---|
| Source name & debugger function name | `demo.math.bump` |
| LLVM IR name & ELF link name | `_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb` |
| Verbose demangled display | `demo.math.bump [fn, u2lg3vc4ejhe5isyhjcos5aap6ocasxb]` |
| Machine interface | `fastcc i32 (i32)`, zero hidden parameters |

Reading the components of `_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb`:
- `_FL3` identifies the FL3 mangling scheme.
- `F` denotes an ordinary function.
- `P4_demo`, `M4_math`, and `N4_bump` introduce the package, module, and leaf identifier using explicit byte lengths.
- `G0_` records zero specialization arguments; ordinary runtime parameters such as `x: u32` live inside the hashed contract rather than the readable view.
- `H` introduces the 32-character base32 digest. A single readable path may correspond to multiple distinct physical entries (for instance, differing in hidden calling context or target ABI), and the digest alone is one-way—it cannot reconstruct the full function signature.

---

## 1. Establish Naming Authority First

Changing a hash function cannot fix structural naming ambiguity. In the legacy V2 mangler (`fcu_iir/src/mono.rs`), dots were replaced by double underscores, causing readable paths like `a.b` and `a__b` to collide. Its digest also depended on unstable compiler internals: package numbering, relative module ordinals, and a `stable_hash` sensitive to filesystem paths and item declaration order. Elsewhere in the pipeline, `fcu_elab/src/ingest.rs` constructed truncated paths from only package name and leaf name, `fcu_iir/src/cgu.rs` merged definitions solely by matching strings, and `luna/src/host/llvm_capi_builder.rs` contained an external-reference fallback that guessed symbol names using an empty environment and two zero digests.

To eliminate every source of ad-hoc naming, `fcu_iir` must freeze a single authoritative naming pipeline **after** [IIR validation](../compilation/iir-and-codegen.md) and **before** CGU partitioning. The data flow below specifies the architectural contract (record names denote design roles):

```text
Package Graph + Source Owner                     ──►  Origin
Origin + Verified Substitution, Runtime Deps,
         and Evidence                            ──►  LogicalInstance
LogicalInstance + Target ABI & Sharing Proof     ──►  PhysicalKey
PhysicalKey + Linkage Policy                     ──►  SymbolRecord
LogicalInstance ──(many-to-one)──► SymbolRecord  ──►  Definitions, References,
                                                      Caches, and Debugger
```

Each stage enforces a strict invariant:

- **`Origin`** identifies where a declaration comes from without relying on consumer aliases or filesystem roots.
- **`LogicalInstance`** retains full language semantics, including exact call-site runtime bindings. Identical [holed core structures](../compilation/runtime-dependent-types.md) do **not** imply identical logical instances when their runtime-dependent substitutions differ.
- **`PhysicalKey`** captures the target-level shareable contract. The projection from `LogicalInstance` to `PhysicalKey` is deterministic and per-instance: compiling a single call site in isolation must produce the exact same `PhysicalKey` as a whole-program build. Naming must never depend on which `MonoKey` arrived first, how many callers exist in the current batch, or downstream optimization decisions.
- **`SymbolRecord`** holds a reference to the canonical full key, its 256-bit digest, linkage policy, exact link name, physical signature, visibility, symbol strength, and defining owner. The many-to-one map from `LogicalInstance` to `SymbolRecord` is stored separately so every logical source remains traceable. Content fingerprints, behavioral certificates, and debug fingerprints are tracked independently for caching.
- **No unnecessary native symbols:** Compile-time evaluations, pure type expressions, and completely eliminated expressions never emit native symbols. A `SymbolRecord` is registered only when codegen actually materializes addressable storage, an executable entry point, or a runtime table.

### 1.1 Declaration Origin

Structured, kind-tagged paths are constructed directly from [package ownership](../code-organization/packages-and-umbrella.md) and resolved parent-child AST/FCU relationships. The mangler must never split a diagnostic display string on `.` characters.

| Hierarchy Level | Canonical Origin Inputs |
|---|---|
| `package` | Declared package name, resolved version (or explicit `unversioned`), provenance source, and coexisting semantic configuration. Provenance distinguishes single project root, sysroot, locked registry/repository source, and workspace-relative member. Paths are normalized relative to the logical project root—never host-machine absolute directories |
| Modules and containers | Chain of modules, static containers, and named owners from the package root to the defining item. Root files do not append synthetic `lib` or `main` segments. Import aliases, prelude injections, re-exports, and consumer access paths never participate |
| Methods and `impl` blocks | Defining package ownership, inherent vs. trait impl, named impl identity or canonical impl head, receiver type, trait arguments, execution phase (runtime vs. comptime), and member name. The impl head preserves every constraint and binding required to disambiguate valid candidates; selected explicit evidence must never be discarded |
| Generated definitions | Enclosing owner, generation role, generator identity, stable expansion site, and output ordinal within that site. Local functions and closures use structural paths inside their lexical owner, ignoring whitespace and comments; identical anonymous nodes under the same parent are disambiguated by syntactic order |
| Specialized artifacts | `Drop` glue keys on the dropped type and its environment; vtables key on interface instance, concrete subject, and slot layout plan; thunks/adapters key on target entry and adaptation direction; effect helpers key on effect operation instance and helper role. When no natural source declaration exists, the artifact is anchored to its canonical owning item |

#### Origin Stability Rules

- Dependency-graph traversal order, import aliases, temporary build directories, and whole-package source hashes must **never** enter package identity.
- The driver must preserve package provenance **before** merging packages by name. If two coexisting packages remain indistinguishable after canonical origin construction, the compiler must report both provenances and require package resolution to supply a stable differentiator.
- Recompiling identical inputs, relocating a repository checkout to a different directory, or inserting unrelated declarations before a named function preserves that function's symbol name. Modifying the syntactic structure enclosing an anonymous closure or local function may legitimately change its local path.

### 1.2 Projecting Logical Instances to Physical Entries

Following the [FCU monomorphization sharing architecture](../compilation/fcu-architecture/04-downstream-no-package.md), each formal parameter is first bound according to the declaration's signature—filling omitted optional defaults, collecting variadic lists, and ordering parameters canonically by declaration order. Four input groups then enter `PhysicalKey`:

1. **Target and role.** Canonical target triple, endianness, pointer width, Flurry calling-ABI identifier, and target CPU features that genuinely affect parameter passing or memory layout, together with the artifact role (function, static data, table, helper entry) and its `Origin`.
2. **Specialization arguments.** Encoded strictly via Flurry's [type identity rules](../type/type-identity.md):
   - Transparent `typealias` definitions resolve to their underlying target.
   - Newtypes preserve their nominal declaration identity.
   - Ordinary type factories evaluate to their resulting type.
   - Normal-form heads (`pure comptime fn Name<...> -> Type`) preserve their head and complete argument list.
   - Ordinary `comptime` values encode under their semantic domain (type, value kind, and canonical payload): lists preserve element order, records encode by semantic field name, and symbols encode verbatim text. Nominal references carry full ownership. **Neither `Tuple` nor `meta.List<Type>` receives a special parameter kind.**
3. **Delivery contract.** Calling convention, variadic flag, per-parameter and return-value passing mode, target representation and layout, environment slots, aliasing constraints, derived paths, and the order and roles of all hidden parameters. Layouts record exact bit/byte width, alignment, field offsets, discriminant representation, and payload placement. Data symbols substitute a storage contract covering mutability, address space, TLS model, and table slot ordering. Comparing raw LLVM `ptr` types alone is never sufficient.
4. **Specialization choices.** Captures every argument-driven behavioral divergence: static dispatch targets, `Drop` glue choices, layout observations (`size_of` / `align_of`), value specializations, and materialized environment constants. References to other functions encode only their stable declaration and specialization choices—the mangler must **never** recursively embed a callee's full symbol or body into the caller's key. Unrelated changes inside a callee's body are tracked by content and dependency fingerprints instead.

#### Encoding Error Rows and Effect Rows

[Error rows and effect rows](../type/rows.md) have distinct algebraic laws and must be encoded separately—never collapsed into identical unordered sets:

- **Error rows:** Deduplicate error tags by full nominal identity, sort them in canonical order, and separately encode the concrete tag-to-payload layout mapping.
- **Effect rows:** Commute **only** tags proved distinct; strictly preserve the relative order of repeated occurrences of the same effect tag; and separately encode evidence slots, direct-passing vs. delimited-continuation protocol choices, and actual execution context. When commutation is allowed, select the lexicographically minimal permitted ordering deterministically.
- **Unresolved obligations and `type_id`:** Unresolved required obligations are rejected during verification before symbol projection. The [unstable `type_id`](../type/type_id.md) must never substitute for a canonical semantic key, nor may symbol projection assume error tags are fixed at 128 bits.

#### Proof-Carrying Sharing and Erasure

Physical sharing is lawful only when backed by a compiler proof. For each declaration, the compiler computes a parameter usage summary tracking which parameters flow exclusively through a uniform erased carrier versus which parameters influence memory layout, operation dispatch, pointer stride arithmetic, reflection, or compile-time constant branching (`inline when`). Recursive call groups are analyzed with a conservative fixed-point pass. A parameter is replaced by a uniform carrier **only** when every relevant use permits erasure.

Local binders are represented by de Bruijn binding depth and slot index so dependency aliasing vs. distinctness is preserved; statically addressable globals record their global origin. Whenever an erasure proof is absent, the specialization difference is retained conservatively. A persistent entity whose captured local environment cannot be closed must be explicitly parameterized first; otherwise the compiler refuses to emit a cross-unit reference.

| Scenario | Logical Instances | Resulting Link Names |
|---|---|---|
| Omitting a default parameter vs. explicitly passing the same default value | Identical | Identical |
| Two distinct custom allocators delivered via the same environment slot with identical error rows, dispatch, and `Drop` behavior | Distinct | **Shared** physical entry; each call site delivers its own allocator handle |
| Default global allocator (eliminating `AllocErr`) vs. custom allocator (retaining `AllocErr`) | Distinct | **Separate** entries; both environment delivery and return protocol differ |
| `*A` and `*B` passed strictly through without dereferencing, stride, or type observation (erasure proved) | Distinct | **Shared** opaque-pointer physical entry (`px`) |
| Same pointers `*A` and `*B`, except body performs pointee-stride indexing or calls distinct `Drop` glue | Distinct | **Separate** entries; impactful specialization difference preserved |
| Two types with identical target memory layout that take different branches in `inline when` | Distinct | **Separate** entries, even though machine signatures are identical |

```flurry
-- Example 1: identical machine signature, different compile-time branch.
-- Even if `A` and `B` are both 4-byte scalars, `tag_of` produces distinct
-- `Specialization Choices` in `PhysicalKey` and MUST NOT share a link name.
pub fn tag_of(x: T) -> u32 where T {
    inline when {
        T == u32 => 1u32,
        else => 2u32,
    }
}

-- Example 2: allocator-parametric entry illustrating two sharing boundaries.
-- Two custom allocators of the same type `Arena` delivered through the same
-- environment slot share one physical entry; `DefaultAllocator` eliminates
-- `AllocErr` from the error row and therefore produces a distinct physical entry.
pub fn alloc_header(
    layout: std.mem.Layout,
) -> !std.mem.DecideAllocErr(allocator) std.mem.RawBlock
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    std.mem.deliver_alloc<allocator>(allocator.allocate(layout))
}
```

Before finalizing any physical merge of two definitions, the compiler cross-checks their projected IIR—comparing constants, cleanup sequences, call targets, observable address relationships, and behavioral invariants (ignoring debug source locations, local display names, and worker thread IDs). If two definitions map to the same `PhysicalKey` yet exhibit different semantic bodies, compilation fails with a diagnostic naming the missing differentiator; picking one arbitrarily is forbidden.

---

## 2. Link-Name Format FL3

Every FL3 symbol begins with the version prefix `_FL3`, immediately followed by a single uppercase role code. All emitted characters belong strictly to `[A-Za-z0-9_]`. Because every segment and argument list is length-prefixed with an explicit decimal count, the demangler never guesses token boundaries by scanning for underscores.

### Formal Grammar

```text
symbol = "_FL3" kind view "H" digest
kind   = "F" | "M" | "S" | "D" | "V" | "T" | "C" | "E" | "W"
view   = path args | path "X" | "Z" "N" id "X" | "ZX"
path   = "P" id { ("M" | "T" | "I" | "L") id } "N" id
id     = positive "_" ascii[positive] | "x" positive "_" hex[2 * positive]
args   = "G" count "_" arg[count]
arg    = "t" ty | "k" | "e"
ty     = ("u" | "i" | "f") positive "_" | "b" | "v" | "w" | "j" | "s"
       | "p" ty | "q" ty | "d" path args | "x"
count  = "0" | positive
digest = base32[32]
```

### Role Codes (`kind`)

| Code | Artifact Role | Typical Leaf Name Convention |
|---|---|---|
| `F` | Ordinary native function | Source function name |
| `M` | Inherent or trait method | Source method name |
| `S` | Static data item | Source static name |
| `D` | Drop glue | `drop` (anchored to owning type) |
| `V` | Virtual dispatch table (`vtable`) | `vtable` (anchored to interface/subject) |
| `T` | Thunk / ABI adapter entry | `thunk` (anchored to target entry) |
| `C` | Lifted closure entry | `closure` (or lexical owner path) |
| `E` | Effect operation / handler / cleanup helper | `effect` |
| `W` | Test, startup, or runtime wrapper helper | `wrapper` |

External fixed names bypass FL3 and are governed by Section 4.

### Path Segments, Identifiers, and Type Views

- **Path hierarchy (`path`):** Begins with package `P`, followed by zero or more intermediate owners tagged `M` (module), `T` (type), `I` (impl), or `L` (lexical scope), and ends with leaf name `N`. Named owners use their declaration name; anonymous `impl` blocks use the readable name of their receiver head (falling back to `impl` if absent); anonymous lexical items use role plus sibling ordinal (such as `lambda2`). Auxiliary entries lacking an independent source leaf anchor on their owner and use the conventional leaf words `drop`, `vtable`, `thunk`, `closure`, `effect`, or `wrapper`. The full hashed key always records exact origin and role regardless of readable abbreviations.
- **Identifier encoding (`id`):** Decimal integers (`positive` > 0) prohibit leading zeros and count **UTF-8 bytes**. An identifier matching `[A-Za-z0-9_]+` is written verbatim as `<len>_<ascii>`. Any other identifier is hex-escaped as `x<byte_len>_<lowercase_hex>`.
  - `a__b` encodes as `4_a__b`.
  - A tool-generated single segment containing a literal dot, `a.b`, encodes as `x3_612e62`.
  - The demangler strictly rejects empty segments, embedded NUL bytes, invalid UTF-8 byte sequences, and redundant hex escapes for strings that could have been written verbatim. Hex-escape support in FL3 does **not** extend [Flurry's source lexical syntax](../basics/lexical.md).
- **Specialization argument view (`args`, `arg`, `ty`):**

| Tag | Meaning | Display Form |
|---|---|---|
| `tu<bits>_`, `ti<bits>_`, `tf<bits>_` | Unsigned int, signed int, float of bit width `<bits>` | `u32`, `i64`, `f64`, ... |
| `tb`, `tv`, `tw`, `tj`, `ts` | `bool`, `void`, `usize`, `isize`, `str` | `bool`, `void`, `usize`, `isize`, `str` |
| `tp<ty>`, `tq<ty>` | Pointer (`*T`), native optional (`?T`) | `*T`, `?T` |
| `td<path><args>` | Named type head with specialization args | `pkg.Mod.Name<...>` |
| `tx` | Type not representable in the compact view grammar | `‹type›` |
| `tpx` | Erased uniform opaque pointer (never mislabeled `*void`) | `*‹opaque›` |
| `k` | Compile-time constant/value argument | `‹value›` |
| `e` | Runtime-dependent environment slot | `‹env›` |

For example, `G3_tu32_tpqbk` demangles to `<u32, *?bool, ‹value›>`. Even when a single parameter slot holds an entire `meta.List<Type>`, it counts as one argument in `count`. The demangler prints `‹…›` placeholders to make elision explicit; these markers are diagnostic notation, never valid copy-pasteable Flurry syntax.

### Fixed 240-Byte Length Budget and Progressive Fallback

To remain portable across object formats, linkers, and debuggers without ad-hoc truncation, every FL3 symbol enforces a strict **240-byte ceiling** (counting `_FL3`, `kind`, `view`, `H`, and the 32-byte digest, excluding platform-imposed leading underscores or calling-convention decorations). The encoder tries the four `view` forms in exact grammar order and selects the first whose total symbol length is `<= 240` bytes:

| Priority | View Grammar Form | Retained Information | Meaning of Omission Markers |
|---:|---|---|---|
| 1 | `path args` | Full path + argument summary | Complete view (`G0_` means zero specialization args) |
| 2 | `path "X"` | Full path only | `X` denotes omitted arguments (distinct from `G0_`) |
| 3 | `"Z" "N" id "X"` | Leaf identifier only | `Z` denotes omitted path prefix; `X` denotes omitted args |
| 4 | `"ZX"` | Role code + digest only | Both path and args exceeded budget |

The encoder short-circuits against the budget and **never** truncates mid-identifier or mid-type. Consequently, symbol abbreviation is purely a function of the canonical symbol inputs—completely independent of worker threads, debug info level, or collision order.

### Demangler Contract (`luna demangle`)

`luna demangle` (with `-v` / `--verbose`) accepts either command-line symbol arguments or line-by-line standard input. Verbose mode preserves the role tag, 32-character digest, and omission markers. Structural demangling validates grammar conformance only; it cannot verify that a digest matches a given source declaration without the full key.

- **Exact parsing & safety:** Exact mode requires consuming the entire input string. Non-FL3 third-party names, unknown version prefixes, integer overflows, truncated inputs, or trailing garbage are preserved verbatim and classified clearly. Before allocating buffers from any parsed length or argument count, the demangler checks remaining input byte bounds so malformed symbols cannot trigger oversized allocations.
- **Object-reader integration:** Binary/object readers strip known target platform decorations before decoding while preserving original spelling. LLVM optimization clone suffixes (such as `.cold` or `.constprop.0`) are separated and displayed only in object-aware mode where provenance is known.

#### Concrete Valid and Rejected FL3 Demangling Cases

| Input String | Verdict | Demangler Interpretation / Rejection Reason |
|---|---|---|
| `_FL3FP4_demoM4_mathN4_bumpG0_H<32-b32>` | Valid (Form 1) | `demo.math.bump` (`G0_` confirms zero specialization arguments) |
| `_FL3FP4_demoM4_mathN4_bumpXH<32-b32>` | Valid (Form 2) | `demo.math.bump<…>` (`X` marks elided arguments, distinct from `G0_`) |
| `_FL3FZN4_bumpXH<32-b32>` | Valid (Form 3) | `…bump<…>` (`Z` marks elided path prefix, leaf preserved) |
| `_FL3FZXH<32-b32>` | Valid (Form 4) | `[fn, <digest>]` (both path and args exceeded 240-byte budget) |
| `_FL3FP4_demoN4_a__bG0_H<32-b32>` | Valid | Verbatim `[A-Za-z0-9_]+` segment `a__b` |
| `_FL3FP4_demoNx3_612e62G0_H<32-b32>` | Valid | Hex-escaped single segment `a.b` (distinct from `M1_aN1_b`) |
| `_FL3FP4_demoNx1_61G0_H<32-b32>` | **Rejected** | Redundant hex escape: `"a"` matches `[A-Za-z0-9_]+` and must be `1_a` |
| `_FL3FP0_N4_bumpG0_H<32-b32>` | **Rejected** | Empty segment (`positive` count must be `> 0`) |
| `_FL3FP4_demoNx1_00G0_H<32-b32>` | **Rejected** | Embedded NUL byte is prohibited |
| `_FL3FP4_demoN4_bumpG99999999_H<32-b32>` | **Rejected** | Count exceeds remaining input bytes; rejected before allocation |
| `_FL3FP4_demoN4_bumpG0_Hshort` | **Rejected** | Truncated digest (must be exactly 32 lowercase base32 chars) |

---

## 3. Canonical Full Key and Reproducible Test Vectors

The 32-character digest commits to a canonical, typed S-expression tree generated directly from Section 1's `PhysicalKey` projection.

### Canonical Tree Serialization Rules

1. **Nodes and leaves:** Bare lowercase ASCII words (with optional hyphens) denote node tags; quoted items denote raw byte strings. Child order is fixed by each node's schema. Empty lists still carry their explicit tag (e.g., `(args)`).
2. **Scalars:** Integers use shortest canonical decimal without leading zeros (`0` for zero, leading `-` for negatives). Fixed-width floats whose semantic domain distinguishes bit patterns (such as `-0.0` vs. `+0.0` or NaN payloads) serialize as big-endian bit strings. Value-equality normalizations happen in the semantic layer prior to serialization.
3. **Unordered collections:** Any semantically unordered set is sorted lexicographically by canonical tree structure—comparing node kind (bytes vs. tagged node), tag bytes, child sequences, or raw byte payload, with shorter prefixes ordering first.
4. **Cyclic / recursive layouts:** Traversed in canonical child order. When traversal encounters an active ancestor on the current path, it emits `(back "0")` for the immediate parent, `(back "1")` for the grandparent, and so on. Acyclic DAG sharing is expanded canonically rather than leaking internal interner pointer or index topology.

### Cryptographic Digest Definition

Let `U(n)` be the shortest unsigned LEB128 encoding of non-negative integer `n`, `||` denote byte concatenation, `S(b)` denote SHA-256 over byte slice `b`, and all lengths be measured in bytes. Each child node delivers 32 raw SHA-256 digest bytes to its parent (any subtree digest cache must include active binder depth and back-edge context):

```text
D(bytes)      = S(0x00 || U(len(bytes)) || bytes)
D((tag c…))   = S(0x01 || U(len(tag)) || tag || U(count(c…)) || D(c₀) || …)
full          = S(ASCII("flurry.link.v3") || 0x00 || D(root))
digest        = base32_lower(full[0..20])
```

`base32_lower(full[0..20])` encodes the first 20 bytes (160 bits) MSB-first in 5-bit groups using the lowercase alphabet `abcdefghijklmnopqrstuvwxyz234567`, yielding exactly 32 characters with no padding. Whitespace, indentation, and formatting quotes in human-readable S-expressions are never hashed.

Because leaves use domain prefix `0x00` and tagged nodes use domain prefix `0x01`, every syntactic form maps to a unique preimage:
- The raw byte leaf `"fn"` hashes `0x00 || 0x02 || "fn"`.
- The zero-child tagged node `(fn)` hashes `0x01 || 0x02 || "fn" || 0x00`.
- Every length and child count is explicitly LEB128-prefixed, eliminating boundary ambiguity between tag bytes and child digests.

### Canonical Test Vectors

The following minimal full key corresponds to `demo.math.bump` (`flurry-1` is the ABI token chosen for this vector):

```text
(link
  (target "x86_64-unknown-linux-gnu" "le" "64" "flurry-1")
  (fn)
  (owner (package "demo" (unversioned) (root) (config))
         (module "math") (function "bump"))
  (args)
  (call (fast) (fixed) (params (direct (u "32"))) (result (direct (u "32")))
        (env) (errors) (effects) (hidden))
  (choices))
```

Computed digests and link name:

```text
full    a6966dd45c224e4ea2583a44e974007f9c204ae18a50c54dc6b2f6697d9782ee
symbol  _FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb
```

**ABI-sensitivity vector:** Changing only `(hidden)` to `(hidden (ctx))` changes the digest segment to `qrozzhfygnz4lq2naiv56z2x655t42kz`, yielding `_FL3FP4_demoM4_mathN4_bumpG0_Hqrozzhfygnz4lq2naiv56z2x655t42kz`. A caller expecting the hidden context parameter cannot link against the zero-hidden-parameter definition. (This vector specifically tests encoding and ABI separation; it does not imply that `bump` itself requires a hidden context.)

---

## 4. Linking Policy, Collision Detection, and Migration

### Symbol Naming Policy by Entry Kind

| Entry Category | Naming and Linkage Rule |
|---|---|
| Native Flurry definitions and references | Both definition and all references draw their FL3 symbol from the same canonical `SymbolRecord`. Cross-CGU linkage visibility, dynamic export visibility, and source-level `pub` access control are decided independently |
| Checked external imports and fixed exports | Prefer an explicit verified external link name when specified; otherwise take the leaf declaration name per the external ABI contract. Calling conventions are validated separately. Preserve existing [C boundary restrictions](../algebraic-effect-and-delimited-continuation/effect-abi.md) (such as empty effect rows) and never rewrite external names |
| Startup, test, runtime library, and device entries | Preserve target-mandated fixed names (`main`, `_start`, etc.). Fixed-name wrappers delegate to the actual FL3 implementation body. Fixed runtime library entries resolve per runtime contract; compiler-synthesized specialized helpers use FL3 |
| LLVM private constants and optimization clones | Items strictly internal to a single module with no cross-unit identity may receive backend-local names. Optimization clones retain association with their original physical entry and never leak back as independent Flurry declarations |

Only attributes and FFI descriptors validated by elaboration control fixed export/import names—never source substring matching—and this proposal introduces no new attributes. Every fixed name must map to a single concrete, deliverable machine boundary: generic families or bodies carrying implicit runtime environments require an explicit concrete adapter entry. Platform symbol prefixes and calling-convention decorations are applied exactly once in the target backend layer. If a fixed name collides with a generated name in the target symbol namespace, the compiler reports both declarations and forbids unilateral renaming.

### Symbol Table as Verification Checkpoint

Before `plan_cgus` and single-module codegen emit any LLVM symbols, a single unified symbol table registers every ordinary call, indirect function pointer address, static global, vtable entry, Drop glue, closure, effect helper, and synthetic call:

- Entries are indexed by digest and verified by full structural `PhysicalKey` comparison on hit.
- One definition may satisfy arbitrarily many references sharing the identical contract.
- Two independent strong definitions conflict; only provably shareable instances sharing the same canonical physical contract may merge.
- Weak linkage follows target rules and must **never** mask an ABI mismatch.
- On a same-name, different-key collision, the compiler reports both declaration paths, roles, the first differing `PhysicalKey` field, and both full 256-bit digests—never silently appending a disambiguating suffix.
- Every merged `LogicalInstance` maps cleanly to its single physical definition and machine signature.

### Cross-Artifact Imports and Trust Boundaries

Cross-artifact native Flurry imports rely on versioned symbol records published by the providing package alongside its objects or archives, carrying the comparable canonical key, full digest, exact FL3 name, and physical signature. Before linking, the driver verifies every participating definition against every participating reference:
- Missing cache records trigger a rebuild when source is available;
- Insufficient source reports an explicit incompatibility diagnostic;
- Filling unknown contracts with zero digests is strictly forbidden.

Bare object files handed directly to a system linker match solely by link-name string—the system linker cannot detect a truncated 160-bit digest collision on its own, nor can external C library headers prove signature matching by symbol name alone.

### Implementation and Acceptance Sequence

1. **Origin and persistence.** Thread structured `Origin` records through the driver, FCU, and `.flimg` serialization; complete the canonical node tag table, field ordering, and test vectors, rejecting missing node kinds explicitly. Verify stability across source ingestion, hot reload, relocated checkouts, reordered packages, varying build parallelism, identically named items in distinct modules, named impls, and anonymous generated items.
2. **Single resolution entry point.** Unify `PhysicalCodegenKey` projection, work-queue equivalence checks, CGU deduplication, `CguSymbolResolver`, and LLVM emission. Delete all legacy fallbacks (`decl_N`, bare indices, and zero-digest guessing). Inject forced digest collisions, same-name different-signature mismatches, duplicate definitions, missing table entries, and wrong-version imports to assert exact diagnostics. Verify every row of Section 1.2's sharing matrix against the real sysroot, including default and custom allocator calls and `Drop` glue.
3. **Cutover and cache isolation.** Flip all writers together, bump the `.flimg` schema and codegen ABI version, and isolate old `.flobj`, `.flbc`, ThinLTO, and link caches. Bind external dependencies by resolved symbol plus ABI/behavioral contract. Confirm that editing a function body without changing its `PhysicalKey` projection recompiles the definition while preserving its link name, and that toggling debug flags affects only debug-sensitive artifacts. Require rebuilding older native packages rather than generating legacy compatibility aliases.
4. **End-to-end artifact verification.** Cross-check `luna dump`, object symbol tables, and standalone linking across static libraries, multi-CGU builds, single-module builds, ThinLTO, test harnesses, and C imports/exports. Migrate old tests asserting `_FL_` prefixes to assert entry role, physical signature, and definition/reference consistency. Exercise the demangler across all four view length forms, malformed inputs, and platform decorations.

### Independent Design-Stage Verification Summary

Prior to integrating FL3 into Luna, standalone verification scripts validated the format end-to-end:
- Computed the exact 62-byte link name for the `demo.math.bump` vector above;
- Tested 10,000 randomized encode/decode round-trips across all four view length forms alongside 10 explicit malformed rejection cases;
- Compiled separate caller and callee ELF objects with LLVM 21: linking with matching FL3 names returned `42` for input `41`, whereas replacing only the caller's reference with the `(hidden (ctx))` digest failed cleanly at link time.

Those standalone experiments did not exercise Luna's type projection, caching, or symbol resolution pipeline. Completing the full canonical node table and cross-package record schema remains a prerequisite before freezing FL3 permanently.

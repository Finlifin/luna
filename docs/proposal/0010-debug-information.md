# Proposal 0010 — Native Debug Information and Source Location Mapping

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0010-debug-information.md)

2026-12-13 · Staged Implementation · Companion to [FL3 Link Names](0009-symbol-mangling.md). Section 7 documents standalone LLVM 21 toolchain experiments.

### Current Implementation Scope

- **CLI flags and defaults:** Luna's native code generation supports `-g`, `-g0`, `--debug-info none|lines|full`, and repeatable `--remap-path-prefix FROM=TO`. DWARF 5 emission via LLVM 21 is verified on Linux ELF. The default level is `none`.
- **Source paths and caching:** Debug builds emit actual source paths; release pipelines can strip host directories via `--remap-path-prefix`. Compile-time expansion locations trace back to the original source location of the current body, with column numbers measured in UTF-8 bytes. When an upstream package image (`.flimg`) lacks relocatable position data, debug builds re-analyze upstream source files. Object cache keys separately track line/column data and binding names.
- **Current `full` coverage:** Supports source subprograms, IIR lexical blocks, named parameters, and simple local bindings, plus scalars, pointers, and plain structs, records, and structural tuples whose fields can be fully described. Pointers preserve known scalar pointee types while other pointees are left unexpanded for now. Struct sizes, alignments, and member offsets are read from the active LLVM module's target data layout, and full-debug cache keys include field names and types. Lifted closures, effect handlers, and computation bodies attach to source as artificial subprograms; compiler-generated cleanup functions never borrow their parent function's source location. Breakpoints work via `break demo.fl:3` or exact FL3 linkage names. Values eliminated by LLVM optimization may report as unavailable.
- **Pending target capabilities:** Enums, bit-packed structs, full resource-invalidation intervals, global variables, captured-environment variable locations, and the Flurry instance index (`.debug_flurry`) remain to be implemented. The sections below specify the complete design.

### Three Core Debugger Questions

Every debug artifact must answer three distinct questions without fabricating unsupported precision:

1. **Where did this machine instruction come from?** Answered by file/line/column tables and true inline call chains.
2. **Which source values are legally observable at this PC?** Answered by lexical scopes, layout-accurate types, and verified liveness/location ranges.
3. **Which logical source instances may be executing here?** Answered by preserving the many-to-one mapping from monomorphized/shared source instances to physical entries.

These three dimensions have independent precision budgets. For example, setting a breakpoint on the addition inside `demo.math.bump` (from [Proposal 0009](0009-symbol-mangling.md)) should expose parameter `x` before the addition executes, while local `y` becomes observable only after assignment succeeds. If LLVM inlines `bump` into `main`, both source sites must remain recoverable simultaneously:

```text
demo.math.bump   /src/demo/math.fl:2:15
  inlined into main   /src/demo/main.fl:7:9
```

---

## 1. User-Selectable Deliverables

Debug emission level is strictly orthogonal to optimization level and to `--build-mode`, which remains a [per-package compile-time input](../../library/build/README.md). Enabling, changing, or disabling debug info must **never** alter `--build-mode`, type identity, control-flow ABI, monomorphization sharing, resource cleanup order, or FL3 link names.

| CLI Option | Deliverable and Guarantee |
|---|---|
| `--debug-info none` or `-g0` | Default mode. Does not load optional debug-info interfaces and emits no debug index. Ordinary link symbols and runtime unwind tables remain independently preserved as required |
| `--debug-info lines` | Emits files, line/column coordinates, statement boundaries, and recoverable inline origins while retaining a usable physical symbol table for stack symbolization. Does not guarantee variable locations, complete types, or standalone function DIEs |
| `--debug-info full` or `-g` | Adds functions, parameters and local bindings, global storage, layout-accurate types, lexical scopes, provable location ranges, and Flurry instance relationships. Under optimization, values without a provable location may report as unavailable |
| `--debug-output embedded` or `--debug-output separate` | Controls storage in the final linked image. ELF defaults to `embedded`; `separate` emits a paired external debug file. Intermediate objects and bitcode always carry their debug metadata forward to link time |
| `--remap-path-prefix FROM=TO` | Repeatable; matches by longest path-component prefix and diagnoses equal-length conflicts. Rewrites emitted debug paths only—never language-observable filenames, macro inputs, or module resolution |

### Command Applicability and Separation of Concerns

These options apply uniformly across `build`, `run`, native `test`, and LLVM IR / assembly dumps. Explicit `--debug-output separate` is accepted only when producing a final linked image. Explicit requests on syntax dumps, check-only runs, interpreter execution, conflicting flags, or unsupported target combinations must emit a clear diagnostic. Note that **omitting debug info**, **splitting debug info into a separate file**, and **stripping ordinary symbols** are three orthogonal operations and must never be conflated silently.

| Invocation Pattern | Expected Behavior |
|---|---|
| `luna build . -g --debug-output separate` (ELF) | Emits linked binary + `<image>.debug` + `.gnu_debuglink`; verifies CRC and build ID |
| `luna build . --debug-info none --debug-output separate` | Diagnostic error: separate debug output requires debug info (`lines` or `full`) |
| `luna check . -g` or syntax-dump with `-g` | Diagnostic error: explicit debug emission is inapplicable to check-only or syntax dumps |
| `luna build . --remap-path-prefix /a/b=/x --remap-path-prefix /a/b=/y` | Diagnostic error: equal-length conflicting prefix mappings |
| `luna build . --remap-path-prefix /a=/x --remap-path-prefix /a/b=/y` | Valid: longest path-component prefix (`/a/b`) wins over `/a` |
| `luna build . -g` on a target without declared debug support | Diagnostic error naming both the target triple and the missing debug capability |

### Linux ELF Current Tooling and Symbolization Workflow

On Linux ELF, `--debug-output embedded` is the default. `--debug-output separate` requires debug info enabled alongside a final linked image: Luna invokes `llvm-objcopy` to move debug sections into `<image>.debug` in the same directory and writes a `.gnu_debuglink` section, verifying both CRC and build ID before publication.

Symbolization queries use `llvm-symbolizer` for addresses and inline stacks and `llvm-nm` for physical symbol entries and address ranges (preferring tool binaries suffixed with `-21` before falling back to unsuffixed names). When symbolizing a split binary, the executable and its `<image>.debug` must reside in the same directory; missing or mismatched debug files fail with an explicit error. Reverse lookup purely by abstract definition or inline site is not yet supported.

```sh
luna build . -o demo --opt-level 2 -g --debug-output separate
luna symbolize --object demo --address 0x401132
luna symbolize --object demo --lookup demo.math.bump
```

#### Query Semantics and Non-Fabrication Rules

- **Address queries (`--address`):** Default input is a linked virtual address. Runtime PCs require a module identifier and load bias, selecting the matching image and subtracting the load bias first. Relocatable object queries require a section plus section-relative offset. Sampled PCs and call return addresses are distinguished explicitly—the symbolizer must never unconditionally subtract 1.
- **Name queries (`--lookup`):** Returns matching source definitions, exact FL3 link names, and every valid address range including inline sites. Entries with only an abstract definition explicitly report "no standalone entry." When multiple instances, package versions, or ICF/link folding yield multiple matches, all candidates are presented for user selection. Without complete origin metadata, lookup falls back strictly to provable FL3 path matching.
- **Lookup precedence:** Check matching native debug records first, then physical symbols and FL3 names across the image and paired debug file, and finally fall back to `module + offset`. Partial answers are valid (line/column without function name, or function name without line/column). Guessing from neighboring functions, unknown-version indexes, or arbitrary local files with the same basename is strictly forbidden.

| Query Input Kind | Normalization Before Lookup | Fallback Hierarchy |
|---|---|---|
| Linked virtual address (default) | Used directly against image address map | Native DWARF -> physical symbol + FL3 -> `module + offset` |
| Runtime PC | Match loaded module ID, subtract load bias | Same precedence; return address vs. sampled PC handled distinctly |
| Relocatable object address | Resolve `(section, section_offset)` explicitly | Section-local DWARF / symbol table only |
| Dotted source name (`--lookup`) | Match verified debug/origin entries first; fall back to provable FL3 path | Enumerate all matching instances; mark abstract-only entries explicitly |

---

## 2. From Source Files to Machine Instructions

Today, `ColdMetaStore` holds file line-start tables, declaration paths, and reflection spans; `BodyIr` holds `SourceRange` and `expansions`; and `IirUnit` holds `spans` and local metadata. Two existing limitations make direct reuse unsound:
1. A flat `scope_depth` integer cannot distinguish two sibling lexical blocks at the same nesting depth.
2. Synthetic expansion handles encoded with `start == u32::MAX` index into their owning `BodyIr`; passing them to a file line table—or retaining them as ordinary spans after `BodyIr` is dropped—produces corrupted locations.

Following the [FCU cold side-table layout](../compilation/dod-and-parallelism.md), debug provenance is structured as seven explicit cold records. Table indices are valid only within their owning unit; persistence relocates file and external references to stable cross-unit keys:

| Cold Record | Ownership and Required Fields |
|---|---|
| `SourceFile` | Owned by source preparation: logical package, package-relative logical path, content checksum, byte length, line-start table, and generation provenance. Distinguishes distinct inputs that share a relative path |
| `SourceSite` | File reference, half-open UTF-8 byte range `[start, end)`, expansion parent chain, original spelling site, use site, and generation role. Missing provenance uses an explicit null sentinel |
| `Scope` | Lexical parent scope, owning function, scope kind, and defining range. Inline call chains are stored separately from lexical parent chains |
| `Binding` | Declaration site, source identifier, owning `Scope`, source type and substitution, parameter ordinal or local slot, projection, and capture provenance. Variable shadowing creates a distinct `Binding` record |
| `InstructionSite` | Maps each IIR operation to its `SourceSite`, `Scope`, statement role, same-line branch discriminator, and true inline chain. Generated cleanup and adapter instructions carry dedicated roles |
| `ValueEvent` | Emission point (before/after an instruction or on a CFG edge), target `Binding`, field fragment, state (`value` / `address` / `constant` / `invalidated`), and reason |
| `FunctionOrigin` | Associated FL3 `SymbolRecord`, original declaration, set of `LogicalInstance`s, mapping from physical parameters to source bindings, artificial helper role, and linked parent entry |

### Persistent File-Local Coordinates

While the global source map is live, global byte offsets are split into `(SourceFile, local_offset)`. If the frontend normalized a UTF-8 BOM or CRLF line endings, an offset map back to the raw file bytes is preserved.

- Lines and columns are **1-based**; columns count **raw UTF-8 bytes**, with horizontal tabs counting as 1 byte (visual editor tab-stop conversion happens in the client).
- Unknown columns—or columns overflowing target DWARF field widths—are encoded as `0`.
- Operations with no meaningful source origin omit a location rather than dumping synthetic code onto line 1.
- Out-of-bounds offsets, single spans crossing two files, or cyclic expansion chains are rejected as corrupted metadata.

| Metadata Condition | Required Handling |
|---|---|
| UTF-8 BOM or CRLF normalized by frontend | Map byte offset back to original raw file bytes before line/column lookup |
| Multi-byte UTF-8 character or `\t` tab | Count raw UTF-8 bytes (`\t` = 1 byte); client UI converts to visual columns |
| Column unknown or exceeds DWARF field width | Encode column as `0` |
| Synthetic instruction with no source origin | Emit no location (never attribute to line `1`) |
| `start == u32::MAX` expansion handle | Resolve through owning `BodyIr` before drop; never pass to file line table |
| Out-of-bounds offset, cross-file span, or cyclic expansion chain | Reject immediately as corrupted debug metadata |

### Separating Macro Expansion from Function Inlining

Debug metadata must preserve two fundamentally different provenance chains:

- **Compile-time expansion (macros, derives, `quote`, templates):** Records both the generator definition and the expansion use site. Ordinary generated instructions default to the nearest actionable user use site, while code originating from user-supplied arguments points back to the user argument's spelling site. Expansion never fabricates a runtime stack frame, and pure `comptime` evaluations eliminated before runtime emit no executable breakpoints.
- **Runtime inlining:** Keeps the callee's source location as the innermost `DILocation` and chains outward through `inlinedAt` back to the call site in the caller, allowing debuggers to reconstruct real logical frames.

| Dimension | Compile-Time Expansion (Macro / Derive / `quote`) | Runtime Function Inlining (`inlinedAt`) |
|---|---|---|
| Runtime stack frame | Never creates a synthetic stack frame | Reconstructs a real logical inline frame |
| Default stepping location | Nearest actionable user use site (or user argument spelling site) | Callee body innermost, chaining to caller call site |
| Storage representation | Expansion parent chain on `SourceSite` | Inline chain on `InstructionSite` / DWARF `inlinedAt` |
| Pure `comptime` code | Provenance metadata only; zero executable breakpoints | Not applicable (runtime executable code only) |

### Side-Table Maintenance During Lowering

Origin and lexical scope trees are snapshotted **before** `BodyIr` is dropped. Every subsequent IIR pass that splits, clones, merges, or deletes instructions updates the side tables in lockstep:
- Merging instructions from mutually exclusive origins retains only their common provable location (marking the instruction implicit if none exists).
- Compiler-synthesized safety checks point to the expression that triggered the check.
- Implicit cleanup calls associate with the real exit site and the cleaned-up binding, whereas a user-defined `Drop` body points to its own source definition.
- Final line-table address ranges are always governed by the actual emitted machine code.

---

## 3. Variables, Types, and Resource States

Variable observability is driven strictly by the [move and initialization checker](../resource-management/moves-and-initialization.md). The ownership verifier determines exact resource states; the debug backend consumes its emitted `ValueEvent`s and never performs a second ad-hoc ownership inference pass. **A live stack address never proves that a logical Flurry binding still owns a valid value.**

| Semantic Event | Debug Emission Behavior |
|---|---|
| Function entry | Bind available source parameters to their physical carriers in source parameter order. Mark implicit environments, effect evidence, return-value buffers, and execution contexts as artificial or hidden |
| Initialization, overwrite, pattern binding | Publish a binding's location only **after** initialization succeeds. Failed pattern arms or failing initialization edges must never publish the new value. Overwrites emit an invalidation of the old value followed by establishment of the new value |
| `Copy`, move, and partial move | Verified `Copy` preserves the source binding's location. Full moves terminate the source binding's range. Partial field moves invalidate whole-aggregate display while retaining individually locatable remaining fields; full display resumes only after re-initialization |
| Branches, loops, and CFG merges | Each predecessor propagates validity independently. Publish a merged value only when all predecessors agree on validity and equivalent locations (or produce a real SSA phi / representable piece-wise location); otherwise terminate the old interval |
| `Drop`, scope exit, and stack-slot reuse | Terminate the old binding at the exact point ownership transfers or expires. Inside a user `Drop` body, its receiver remains observable in its own scope. A reused stack slot must never display a new binding's bytes under an expired variable name |
| Optimization, tail calls, and inlining | Represent values via registers, stack addresses, constants, bit/byte pieces, or unavailable. Emit inline frames only for real inline records. Never fabricate stale values when no machine location exists, and never insert extra evaluations or extend resource lifetimes solely for debugging |

#### Worked Example: Partial Move and Conditional Re-Initialization

```flurry
struct Pair {
    a: OwnedBuf,
    b: OwnedBuf,
}

fn inspect_partial(initial: Pair, restore: bool) {
    var p: Pair = initial;
    -- PC1: both `p.a` and `p.b` are live; whole `p` is observable.
    consume(p.a);
    -- PC2: whole `p` is invalidated; only piece `p.b` remains live.
    if restore {
        p.a = make_buf();
        -- PC3: both `p.a` and `p.b` are live again on this branch.
    }
    -- PC4 (merge): `p.a` is uninitialized on the false edge.
    -- Even if `p` still occupies the same stack slot, the debug backend MUST NOT
    -- resurrect whole `p` here; only `p.b` is provably valid.
    consume(p.b);
}
```

Whenever native debug formats cannot faithfully describe a partially valid aggregate, the backend marks the whole value unavailable rather than exposing moved-from memory. A variable may be labeled specifically as "moved out" only when final-PC state evidence proves the move; absent that proof, the debugger reports "unavailable."

#### Worked Example: Shadowing, Fallible Pattern Binding, and `Drop` Scope Exit

```flurry
enum ParseErr {
    Empty,
}

fn shadow_and_match(input: ?u32) -> !ParseErr u32 {
    let val: u32 = 10u32;            -- Binding #1 (`val` in outer scope)
    if input is x? do {
        -- Failed match edge NEVER publishes `x`.
        let val: u32 = x +% val;     -- Binding #2 shadows Binding #1 in inner scope
        return val;
    }
    -- Exiting the `if` scope terminates Binding #2; Binding #1 remains live here.
    error ParseErr.Empty
}
```

At every CFG edge, `ValueEvent` records track Binding #1 and Binding #2 under distinct `Binding` IDs rather than merging them by name. When an owned value leaves scope and invokes a user-defined `Drop` method, the caller's binding terminates at ownership transfer while the `Drop` implementation observes its own valid receiver inside the `Drop` subprogram's scope.

### Type Information Must Match Real Target Layout

Debug types are synthesized jointly from the verified logical type, runtime-dependency slot map, and target data layout. Canonical `(logical_type, target_layout)` pairs are deduplicated; recursive types register forward declarations before populating members. Deduplicating purely by LLVM IR type, byte size, or `type_id` loses nominal provenance and is prohibited. Debuggers and symbolizers must **never** invoke code inside the debuggee (such as formatting, discriminant probing, `Drop`, or environment-fetch methods) to inspect a value.

| Flurry Construct | Debug Projection |
|---|---|
| Primitives, pointers, arrays, aggregates, statics | Emit exact bit width, signedness, element layout, member offsets, alignment, address space, and concrete storage. Statics keep both source name and FL3 linkage name; TLS uses target-native TLS expressions. Storage-free constants emit constant values only when exact |
| `typealias`, newtypes, normal forms, tuples | Transparent aliases serve as readable typedef hints; newtypes receive distinct debug type identities. Normal forms retain their head and specialization arguments alongside a layout view. Structural tuples project fields via ordinary aggregate metadata |
| `?T`, `enum`, `!E T` | Consume the exact target-selected tag, niche, zero-sized payload, open-tag, or other discriminant plan. Display only the provably active variant. If variant discrimination would require executing user code, display the raw representation and unknown tag state |
| Bitfields, `BitVec`, dynamically sized types (DSTs) | Interpret using target endianness, exact bit offsets, valid bit widths, and accessible dynamic length fields. Where native debug formats lack expressiveness, expose only provably valid containers and bounds—never present padding bits as user fields |
| Closures, dynamic interfaces, runtime dependencies | Map captures to their actual environment layout and field projections; never fabricate separated environment handles as struct fields of the value itself. When a dynamic subject cannot be resolved without inspecting an opaque vtable or environment, display the interface and carrier |
| Errors, effects, and resumption | Decode error values via their result layout. Tag effect requests, handlers, resumptions, cancellations, and cleanup thunks with explicit roles and source origins. Ordinary backtraces promise only real machine frames and inline frames |

#### Illustrating Nominal vs. Structural Debug Type Identity

```flurry
pub typealias RawPort = u16;      -- Debug typedef hint aliasing `u16`
pub newtype TcpPort = u16;        -- Distinct debug type identity (not merged with `u16`)

pub enum ConnectErr {
    Refused,
    TimedOut,
}

pub fn connect_port(port: TcpPort) -> !ConnectErr ?u32 {
    -- `port` keeps nominal type `TcpPort` rather than collapsing to `u16`.
    -- Return value consumes the exact target discriminant/niche plan for `!ConnectErr ?u32`
    -- without calling any user method inside the debuggee.
    let raw: RawPort = port.as(u16);
    if raw == 0u16 {
        return error ConnectErr.Refused;
    }
    let handle: ?u32 = raw.as(u32);
    handle
}
```

Under the [effect control ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md), a suspended continuation may reside off the active machine stack. Reconstructing cross-stack logical traces requires dedicated runtime frame descriptors and live continuation snapshots beyond what static DWARF line tables can encode. This proposal makes zero changes to OSDCU, C FFI boundaries, unwind tables, or thread state, and introduces no debug-only hidden runtime parameters.

---

## 4. Shared Entries and Flurry Queries

In `--debug-info full` mode, each emittable physical body receives one concrete subprogram DIE:
- `DW_AT_name` holds the original dot-separated Flurry source path.
- `DW_AT_linkage_name` reuses the exact LLVM name from [Proposal 0009's `SymbolRecord`](0009-symbol-mangling.md).
- External fixed names are recorded verbatim, while synthetic wrappers and internal bodies each carry their own distinct ownership. Display names must never be fed back into the mangler.

### Handling Shared Physical Entries Honestly

Suppose two call sites pass distinct custom allocators `alloc_a` and `alloc_b` into the same shared physical entry. Knowing only the executing PC inside that entry, the debugger can truthfully show the environment slot and its live carrier—even if the current binary happens to have only one call site, it must not hardcode that caller's local variable name as a fixed identity for every invocation. Likewise, when `*A` and `*B` share an erased uniform-pointer entry, the DWARF parameter type must describe their common provable representation (using an opaque pointer type when needed) rather than arbitrarily picking `*A` or `*B`.

| Inspection Context | What May Be Reported Truthfully | What Is Strictly Prohibited |
|---|---|---|
| Breakpoint at callee PC only (shared allocator entry) | Live environment slot and runtime carrier value; full candidate set of logical instances from `.debug_flurry` | Hardcoding `alloc_a` as a static identity even if only one call site exists in the current build |
| Breakpoint in erased `*A`/`*B` shared entry | Common provable opaque pointer description | Arbitrarily labeling the DWARF parameter `*A` or `*B` |
| Direct call or inlined site with verified `CallSite` record | Narrowed `possible_instances[]` justified by caller/inline chain and argument mapping | Fabricating a unique instance across tail calls, indirect calls, or missing stack frames |

### Standard Debug Info First, Optional `.debug_flurry` Index Second

Source breakpoints, line tables, types, variable locations, and inline stacks live in standard native debug formats (DWARF 5 on ELF) so unmodified system debuggers work out of the box. Flurry-specific provenance that standard formats cannot express—especially many-to-one logical instance mappings and expansion chains—is stored in an optional versioned extension consumed by `luna symbolize` and future debug adapters. On ELF in `full` mode, v1 places this index in a non-loadable section `.debug_flurry`:

```text
Header    (schema, target, symbol_format, image_id, table_directory)
Entry     (linkage, physical_digest, role, owner, instances[], ranges[])
Instance  (entry, declaration, source_types[], binding_to_slot[], choices[])
Origin    (definition, expansion_site, parent_origin, generation_kind)
CallSite  (caller, final_range, inline_chain, callee, possible_instances[])
```

| `.debug_flurry` Table | Stored Static Contract | Strictly Excluded Data |
|---|---|---|
| `Header` | Format schema version, target triple, symbol format (`FL3`), image build ID, sorted table directory `(offset, len, count)` | Absolute host build paths or process environment |
| `Entry` | Exact FL3 linkage name, 256-bit physical digest, role, canonical owner, logical instance list, final section-relative half-open ranges | Guessed addresses derived from IIR order |
| `Instance` | Back-reference to `Entry`, source declaration, logical source types, binding-to-slot map, specialization choices | Heap pointers, stack frame addresses, live object contents |
| `Origin` | Definition site, macro/derive expansion site, acyclic parent origin link, generation kind | Cyclic chains or unresolved `BodyIr`-local handles |
| `CallSite` | Caller entry, final machine range, inline chain, callee entry, provably narrowed `possible_instances[]` | Speculative single-instance attribution across tail/indirect/missing frames |

#### Construction, Soundness, and Validation Rules

- **Addressless CGU collection, post-link resolution:** Each CGU collects addressless records and caches them alongside its object/bitcode (and per archive member). After linking—and strictly **before** stripping—the linker pass merges records using final symbol addresses, relocation results, and native DWARF ranges; IIR order is never used to guess addresses. Ranges are half-open section-relative offsets permitting discontinuous, overlapping, or empty sets; fully eliminated entries never claim standalone addresses. ICF folding and optimization clones preserve full candidate sets.
- **Strict `CallSite` evidence:** `CallSite` entries are populated only when the linked artifact preserves uniquely attributable call-site evidence. Sufficient call-site, inline-chain, and argument-mapping data may narrow `possible_instances[]`, whereas tail calls, indirect calls, missing frames, or ambiguous addresses must never fabricate a single deterministic instance. The index stores slot relationships and static origins only—never heap addresses, stack frame addresses, live runtime object contents, or solver state.
- **Canonical layout and fail-safe loading:** Tables are sorted by canonical keys, strings are deduplicated, and `table_directory` records exact byte offsets, lengths, and entry counts. Readers validate schema version, target, image ID, byte ranges, table references, and acyclic parent chains before use. Unknown or corrupted extension data disables only the extension while preserving verified native DWARF; conversely, if a build explicitly requests `.debug_flurry` generation and emission fails, the build fails immediately rather than caching a partial artifact.

---

## 5. FCU and LLVM Integration

### Per-CGU Lifecycle

1. **Unified policy propagation:** Compilation, native tests, single-module emission, and parallel CGU workers all pass the same debug configuration. `fcu_iir::LlvmBuilderSink` exposes structured callbacks partitioned by module, function, source location, and variable events. Upstream passes supply only structured data and unit-local handles; LLVM metadata handles must never cross `LLVMContext` boundaries or be persisted.
2. **Module initialization (`begin_module`):** `LlvmCapiBuilderSink::begin_module` dynamically loads and verifies the [LLVM-C DebugInfo API](https://llvm.org/doxygen/group__LLVMCCoreDebugInfo.html), creates a module-scoped `DIBuilder`, emits module flags (`Debug Info Version` and target debug format version), creates one `DICompileUnit` per CGU, and interns one `DIFile` per logical source file (multiple source files may coexist in one CGU). Metadata records the true optimization flag, producer string, and remapped paths—never dumping raw full command lines.
3. **Subprogram attachment (`emit_unit_body_unchecked`):** After defining an LLVM function, create its `DISubprogram` and attach it via `LLVMSetSubprogram`. Source functions, real helper entries, and external declarations are handled separately. Subroutine type arrays place the return type first followed by parameters; artificial parameters never shift user parameter ordinals (`arg: 1..N`). Local blocks emit `DILexicalBlock` scopes, and cross-file expansions preserve their true `DIFile`.
4. **Instruction locations (`emit_inst`):** Save the active location when descending into sub-expressions and restore or clear it on return, error, basic-block switch, or auxiliary function synthesis. Apply `LLVMDIBuilderCreateDebugLocation` and `LLVMSetCurrentDebugLocation2` before emitting instructions. Synthetic prologues, stack-slot allocas, and trampolines never inherit the previous statement's location; call instructions specifically carry the **call-site** location rather than the location of the final argument expression.
5. **Variable locations and kill records:** Emit `#dbg_declare` only for bindings sustainably described by a stable address across their lifetime. Prefer `#dbg_value` (with dereference `DIExpression`s or piece fragments as needed) for values that move, split, or expire mid-scope. On LLVM 21, emit debug records via `LLVMDIBuilderInsertDeclareRecord*` and `LLVMDIBuilderInsertDbgValueRecord*`. At move or expiry edges, emit explicit kill records so a scope-wide `#dbg_declare` can never resurrect an expired binding. Optimization passes preserve, merge, or drop locations per [LLVM's HowToUpdateDebugInfo rules](https://llvm.org/docs/HowToUpdateDebugInfo.html) and [LLVM Source Level Debugging](https://llvm.org/docs/SourceLevelDebugging.html).
6. **Finalization (`end_module`):** Always invoke `LLVMDIBuilderFinalize` exactly once **before** pre-optimization module verification—even when module verification is disabled—resolving all forward metadata references before emitting IR, bitcode, or object files. Verify again after optimization. On error paths, tear down both builder and context cleanly without publishing half-built artifacts. ThinLTO cross-module imports carry original `DIFile` and inline chains, resolving concrete addresses only at final link.

```text
begin_module (load LLVM-C DI API, DIBuilder, DICompileUnit, DIFile)
     │
     ▼
emit_unit_body_unchecked (DISubprogram, LLVMSetSubprogram, DILexicalBlock)
     │
     ▼
emit_inst (save/restore DILocation; call-site loc; #dbg_declare / #dbg_value / kill)
     │
     ▼
end_module (MANDATORY LLVMDIBuilderFinalize ─► pre-opt verify ─► opt ─► post-opt verify ─► emit)
```

| LLVM 21 Debug Record | When to Emit | Soundness Rule |
|---|---|---|
| `LLVMDIBuilderInsertDeclareRecord*` (`#dbg_declare`) | Bindings stably addressable for their entire active scope | Never use if the binding can move out early while its stack slot is reused |
| `LLVMDIBuilderInsertDbgValueRecord*` (`#dbg_value`) | SSA values, register carriers, constants, deref/piece expressions | Preferred for bindings that move, split into fields, or change carriers |
| `#dbg_value(poison, ...)` kill record | Move, partial-move invalidation, overwrite, or expiry edge | Explicitly terminates the prior location range without altering `.text` |

### Language-Code Compatibility Boundary

The [LLVM 21 C API enumeration](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/include/llvm-c/DebugInfo.h) contains no Flurry entry, and its [implementation switch](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/lib/IR/DebugInfo.cpp#L963-L972) maps only known enum values to DWARF language codes rather than accepting arbitrary vendor IDs.

For v1 ELF output through LLVM-C, Luna therefore emits `LLVMDWARFSourceLanguageC` as a compatibility code while identifying Flurry explicitly in the `DICompileUnit` producer string and in `.debug_flurry`. When an official Flurry DWARF language code and toolchain support become available, switching to it will bump the debug format version.

This compatibility choice carries explicit behavioral expectations:
- Some third-party debuggers may parse interactive expressions under C rules or favor linkage names over dot-separated source names.
- V1 guarantees source-line breakpoints, exact FL3 linkage-name breakpoints, and read-only value inspection; dot-separated name lookup is assisted by Luna tooling, without claiming native Flurry expression evaluation or function calling inside unmodified third-party debuggers.
- The DWARF language code has zero effect on actual machine calling conventions.

---

## 6. Artifacts, Paths, and Caching

### Target Debug Formats and Split Flows

| Target Platform | Debug Artifact Plan |
|---|---|
| **ELF (v1)** | LLVM DWARF 5 with linker-generated build ID. In `separate` mode: retain debug sections and full symbol table, append `.debug_flurry` and finalize `<image>.debug`, then strip debug sections from the main executable and add `.gnu_debuglink`. Validate both build ID and CRC, rejecting mismatches; see [GDB Separate Debug Files](https://sourceware.org/gdb/current/onlinedocs/gdb.html/Separate-Debug-Files.html) |
| **Mach-O (planned)** | DWARF paired with [dsymutil](https://llvm.org/docs/CommandGuide/dsymutil.html) `.dSYM` bundles matched by architecture and UUID; retain required object files until dSYM collection finishes |
| **Windows MSVC (planned)** | Target-toolchain [CodeView and PDB](https://llvm.org/docs/PDB/index.html) matched by GUID and age; ELF split mechanics do not apply to PDB |
| **Other targets** | Each backend declares supported levels, formats, and required external tools; explicit requests for unsupported outputs report the target and missing capability |

### Path Privacy and Reproducibility

Paths default to relocatable logical source roots distinguishing packages and generated origins, with optional explicit remapping to a developer checkout. File checksums are retained to warn on source drift. By default, debug artifacts never embed full source text, absolute build directories, process environment variables, or arbitrary compile-time strings. Real type names, variable names, and observable constants may still appear in debug files, which release pipelines can archive separately from shipped binaries. Once a separate debug file's checksum/CRC is computed, the file must remain immutable.

### Incremental Cache Key Partitioning

Consistent with Flurry's [incremental query architecture](../compilation/incremental-queries.md), semantic code reuse and debug artifact reuse are factored cleanly:

```text
CodeKey   = Existing codegen inputs + FL3 version + resolved def/ref contracts
DebugKey  = Debug level + format/version + producer + target tool capabilities
            + emitted debug descriptions
ObjectKey = hash(CodeKey, DebugKey)
LinkKey   = hash(object/archive inputs, link flags, split/strip policy,
                 extension version, index inputs)
```

Key invalidation and integrity rules:
- `--debug-info none` maps to a fixed empty `DebugKey`. Higher levels include locations, line tables, path-remapping results, source checksums, and inline origins; only `full` includes local binding names, scopes, types, and `ValueEvent`s. The post-link `.debug_flurry` index invalidates independently. Changing only `--debug-output embedded` vs. `separate` reuses cached object files directly whenever object contents are unchanged.
- Inserting blank lines above a function invalidates its line table even when the semantic `CodeKey` hits cleanly. Renaming a local variable invalidates full debug info referencing that name. Edits touching compile-time-inspected locations, attributes, or source text also invalidate the affected semantic queries per normal dependency rules.
- `.flimg` archives persist relocatable origin and binding tables on demand; when a cached image lacks the requested debug level, the compiler recovers from source or regenerates. If only a legacy image exists without source, report the package and missing debug data—never substitute reflection spans for per-instruction debug sites. ThinLTO caches must distinguish debug inputs, especially cross-module imported source origins.
- Note that the current host `.flbc` emission path writes bitcode via `LLVMWriteBitcodeToMemoryBuffer`. When wiring ThinLTO, verify that emitted bitcode actually contains module summaries, module hashes, and linker import records—merely reading back valid bitcode does not prove ThinLTO or import-cache reuse is active.
- Build and validate the main image and any paired `.debug` file via temporary paths, then publish the complete artifact manifest atomically. Cache hits must validate every requested output component; a missing, truncated, or mismatched separate debug file triggers regeneration of the affected delivery step rather than reporting a false cache hit solely because the executable exists.

#### Concrete Cache Invalidation Matrix

| Source or Flag Change | `CodeKey` | `DebugKey` (`lines`) | `DebugKey` (`full`) | `ObjectKey` | `LinkKey` |
|---|---|---|---|---|---|
| Insert blank lines above a function (no comptime line query) | Hit | **Miss** | **Miss** | **Miss** (if DI enabled) | **Miss** |
| Rename a local variable only | Hit | Hit | **Miss** | **Miss** (in `full` only) | **Miss** (in `full` only) |
| Edit function body without changing `PhysicalKey` | **Miss** | Depends on lines | **Miss** | **Miss** | **Miss** |
| Toggle `--debug-output embedded` <-> `separate` (same `-g`) | Hit | Hit | Hit | **Hit** (objects reused) | **Miss** (re-link/split only) |
| Delete or corrupt `<image>.debug` while `<image>` exists | Hit | Hit | Hit | Hit | **Miss** (re-deliver split output) |
| Upstream `.flimg` lacks relocatable debug positions | Hit | Re-analyze source | Re-analyze source | Rebuild or diagnose if source absent | Re-link |

---

## 7. Standalone Experiments and Post-Integration Acceptance

To validate toolchain expressiveness before full Luna integration, Proposal 0009's `demo.math.bump` was constructed directly through the LLVM 21.1.8 C API on x86-64 Linux, lowered from bitcode to an ELF object, and linked with an independent caller. These measurements validate LLVM/LLD/GDB capabilities only and did not compile Flurry source through Luna. Offsets below are relative to the function start in that build and are not fixed across compilers or flags.

| Experiment | Observed Result |
|---|---|
| No DI, `LineTablesOnly`, and `FullDebug` at `-O0` | All three objects produced **identical `.text` bytes**. Both DI objects passed `llvm-dwarfdump-21 --verify`, and line tables mapped `+2` and `+5` to `math.fl:2:15` and `math.fl:3:5` respectively |
| `FullDebug` at `-O0` | `DW_AT_name` = `demo.math.bump`, `DW_AT_linkage_name` = full FL3 symbol. Parameter `x` was live on `[2, 5)` and local `y` on `[5, 6)`, with the same physical register transitioning cleanly between the two source values |
| Synthetic location kill at `-O2` | Inserting `#dbg_value(i32 poison, !9, !DIExpression(), !12)` right after the `add` shortened `x`'s `RDI` location from the entire function (control) to `[0, 3)`, leaving only `y` live in `RAX` at return—with **identical `.text` bytes**. (Tests the kill mechanism only; ordinary `u32` addition does not move `x`) |
| Two modules merged via `llvm-link-21` + `default<O2>` | `llvm-symbolizer-21 --functions=short --inlines` returned the exact two-frame inline stack shown in the opening example, backed by a real DWARF inline record |
| Standalone ThinLTO (LLVM 21.1.8 + LLD 23.1.5) | Both modules ran `thinlto-pre-link<O2>` with `-module-summary -module-hash` into a shared LLD ThinLTO cache. Changing only the callee's debug line changed the reported inline frame line `2 -> 3 -> 2` while keeping the call site at `main.fl:7:9`; cached object counts progressed `2 -> 4 -> 4` with identical `.text` bytes |
| Separate `.debug` file with GDB 18.1 | Pairing the stripped binary with its matching `.debug` file resolved both `break math.fl:2` and `break <FL3-linkage-name>` to `+2`, and `info scope` displayed the exact variable ranges. GDB noted ignoring `.debug_names` and did not resolve `break demo.math.bump` directly. Fault-injecting a mismatched `.debug` file triggered CRC failure and GDB rejected it |
| `LineTablesOnly` + stripped ordinary symbols | Symbolizing the stripped executable returned exact file and column with function name `??`; explicitly querying `--functions=linkage` against the matched `.debug` recovered the FL3 symbol. Tools must distinguish [short source-name vs. linkage-name queries](https://llvm.org/docs/CommandGuide/llvm-symbolizer.html) |

<details>
<summary>Reproducible minimal FullDebug LLVM IR vector (`bump.ll`)</summary>

Save the IR below as `bump.ll`. It was captured from the standalone `DIBuilder` experiment; textual IR is provided for reproduction while Luna's production emitter uses LLVM-C directly.

```llvm
source_filename = "math.fl"
target triple = "x86_64-unknown-linux-gnu"

define fastcc i32 @_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb(i32 %0) !dbg !4 {
entry:
    #dbg_value(i32 %0, !9, !DIExpression(), !11)
  %y = add i32 %0, 1, !dbg !12
    #dbg_value(i32 %y, !10, !DIExpression(), !12)
  ret i32 %y, !dbg !13
}

!llvm.module.flags = !{!0, !1}
!llvm.dbg.cu = !{!2}

!0 = !{i32 2, !"Debug Info Version", i32 3}
!1 = !{i32 2, !"Dwarf Version", i32 5}
!2 = distinct !DICompileUnit(language: DW_LANG_C, file: !3, producer: "Luna Flurry design probe", isOptimized: false, runtimeVersion: 0, emissionKind: FullDebug, splitDebugInlining: false)
!3 = !DIFile(filename: "math.fl", directory: "/src/demo")
!4 = distinct !DISubprogram(name: "demo.math.bump", linkageName: "_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb", scope: !3, file: !3, line: 1, type: !5, scopeLine: 1, spFlags: DISPFlagDefinition, unit: !2, retainedNodes: !8)
!5 = !DISubroutineType(types: !6)
!6 = !{!7, !7}
!7 = !DIBasicType(name: "u32", size: 32, encoding: DW_ATE_unsigned)
!8 = !{!9, !10}
!9 = !DILocalVariable(name: "x", arg: 1, scope: !4, file: !3, line: 1, type: !7)
!10 = !DILocalVariable(name: "y", scope: !4, file: !3, line: 2, type: !7, align: 32)
!11 = !DILocation(line: 1, column: 13, scope: !4)
!12 = !DILocation(line: 2, column: 15, scope: !4)
!13 = !DILocation(line: 3, column: 5, scope: !4)
```

```sh
llvm-as-21 bump.ll -o bump.bc
llc-21 -O0 -filetype=obj bump.bc -o bump.o
llvm-dwarfdump-21 --verify bump.o
llvm-dwarfdump-21 --debug-info --debug-line bump.o
llvm-symbolizer-21 --obj=bump.o --functions=short 0x2 0x5
llvm-symbolizer-21 --obj=bump.o --functions=linkage 0x2
```

To reproduce the `-O2` kill-record comparison, insert `#dbg_value(i32 poison, !9, !DIExpression(), !12)` immediately after `%y = add`, run both variants through `opt-21 -passes='default<O2>,verify'` and `llc-21 -O2 -filetype=obj`, and compare both emitted DWARF variable location ranges and disassembled machine instructions—never stopping at module verification alone.

</details>

#### Key Metadata Nodes in the `bump.ll` Vector

| Metadata Node | Role in DWARF 5 Output |
|---|---|
| `!0`, `!1` | Module flags pinning LLVM Debug Info Version 3 and DWARF Version 5 |
| `!2`, `!3` | `DICompileUnit` (v1 `DW_LANG_C` compatibility + Luna producer) and `DIFile` (`math.fl`, `/src/demo`) |
| `!4` | `DISubprogram` pairing dotted `name: "demo.math.bump"` with exact FL3 `linkageName` |
| `!5`, `!6`, `!7` | Subroutine type `{return, param1}` = `{u32, u32}` with unsigned 32-bit `DIBasicType` |
| `!9`, `!10` | `DILocalVariable` records for parameter `x` (`arg: 1`) and local `y` (`align: 32`) |
| `!11`, `!12`, `!13` | 1-based line and UTF-8 byte-column `DILocation`s attached to parameter entry, `add`, and `ret` |

### Post-Integration Acceptance Sequence

Full rollout inside Luna proceeds through four end-to-end verification milestones against real sysroot builds:

1. **Line tables.**
   - Exercise multi-file projects against the real sysroot covering cross-package calls, closures, macros, and templates.
   - Include edge cases: same-named files in different directories, horizontal tabs, CRLF line endings, multi-byte UTF-8 text, locationless synthetic instructions, and nested call-site location restoration.
   - Cross-check cold builds, hot reloads, blank-line edits, and relocated repository checkouts.
2. **Variables and types.**
   - Stop at multiple PCs inside the same live executable and read actual runtime values against expected program state—never stopping at metadata presence checks alone.
   - Cover parameters, shadowed bindings, partial moves, failed initializations, branch re-initializations, captured environments, and `Drop` receivers.
   - Cover common aggregate layouts, bitfields, `!E T` error unions, and `?T` optionals.
3. **Sharing and optimization.**
   - Compile with the real default allocator plus two distinct custom allocators to verify physical entry counts, call-site attribution, and honest candidate display when unique attribution is impossible.
   - Cover combined errors and effects, resumption helpers, `-O0` vs. `-O2`, cross-CGU inlining, ThinLTO, dead-code elimination, and ICF folding.
   - Confirm that toggling debug info leaves program output, resource cleanup order, and external ABI strictly invariant.
4. **Release packaging and fault recovery.**
   - Verify separate debug files, `--remap-path-prefix`, debug-level transitions, stale caches, mismatched images, corrupted `.debug_flurry` sections, and missing external tools.
   - Record compile time, peak RSS memory, and object/debug artifact sizes.
   - Mach-O and Windows MSVC support may be declared only after completing native verification on each platform's own toolchain.

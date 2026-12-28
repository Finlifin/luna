# DOD Data Layout, Isomorphic Persistence, and Parallelism

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/dod-and-parallelism.md)

> [!NOTE]
> This specification builds on [Incremental Compilation Architecture and Language Locality Constraints](incremental-architecture.md) to define the CPU cache-line-oriented memory layouts, zero-copy `mmap` persistence invariants, Rust safety rules, and multi-core lock-free parallel scheduling architecture.
>
> For the complete end-state implementation-level specification that eliminates `nir::Package` (`SemanticPool`, `Fcu`, `PerThread`, `UnitElab`, `BodyIr`, `ComptimeVm`, `FnVerify`, `IirUnit`, and `.flimg`), see [**FCU Architecture Overview and Roadmap**](fcu-architecture/00-overview-and-roadmap.md).

---

## Overview

Instruction-level profiling of the earlier Flurry compiler (from the historical 2026-12-05 elaboration profiling baseline) revealed two compounding architectural bottlenecks:

1. **Heap-tree churn on hot paths**: Recursive heap-allocated trees (`Term`, `Expr`, `BTreeMap`) consumed over **20%–25%** of hot-path execution time purely in allocation, deep cloning, and recursive destruction (`drop_glue`), while scattering pointers across disjoint cache lines.
2. **Manual binary serialization debt**: Maintaining thousands of lines of hand-written binary serialization codecs proved fragile, added deserialization latency on every cold start, and failed to capture complete front-end and elaboration intermediate state cleanly.

The core architectural remedy is **isomorphic memory and disk persistence**: replacing pointer-chasing heap trees with dense `u32` index arrays, hot/cold Structure-of-Arrays (SoA) separation, and 4KB page-aligned relative-offset blocks. This aligns hot traversal loops directly with 64-byte CPU cache lines, reduces cold-start cache loading to zero-copy OS demand-paged `mmap` of immutable images, and removes shared mutable state barriers to unlock module-level and function-level lock-free parallelism.

---

## 1. Runtime Data Layout (64B Cache-Line Alignment and Lock-Free Parallelism)

### 1. Position-Independent Dense Handles: `1-bit Local/Import + 31-bit` Index

The compiler rejects both 64-bit raw pointers (non-serializable, doubles memory bandwidth) and fixed `12-bit module ID + 20-bit local index` bit-splits (which cap workspaces at 4,096 modules and hard-couple disk images to process-local module numbering). Instead, core semantic handles use a **position-independent dual-track 32-bit index**:

```text
31  30                                                         0
+---+----------------------------------------------------------+
| 0 | Local dense index within current module / section (2.1B) |  -> 100% Position-Independent
+---+----------------------------------------------------------+
| 1 | Local slot index into module header ImportTable          |  -> Bound once on load via 128-bit hash
+---+----------------------------------------------------------+
```

| Bit Layout | Meaning | Capacity & Relocation Property |
|---|---|---|
| `0` (MSB) + 31-bit index | Dense local index inside the **current module or section** | Up to `2³¹` (~2.14 billion) local entries; 100% position-independent across workspaces with zero renumbering |
| `1` (MSB) + 31-bit index | Local slot index into the module header's **`ImportTable`** | Each `ImportTable` entry stores the target module's 128-bit content hash and the target declaration's stable fingerprint; on load, validating and binding only the compact `ImportTable` immediately activates tens of thousands of internal references |
| Reserved indices `0..N` | Global built-in atoms and primitive types (`void`, `bool`, `i32`, `u64`, `usize`, `str`, `Type`, etc.) | `O(1)` identity recognition during semantic analysis with zero table lookups |

Crucially, this design **eliminates global monotonic counters**: temporary bindings, expansion origins, and synthetic nodes created inside a function body use **declaration-local or function-local indices**. Consequently, a cache miss in one upstream function never shifts IDs or triggers cascading invalidation in subsequent functions, and concurrent worker threads never contend on global atomic counters.

### 2. SoA Hot/Cold Separation and Padding Elimination

Parallel arrays group fields strictly by access frequency so hot loops never pull cold metadata into 64-byte L1 cache lines:

- **2-bit compact dependency state bitmap**: Compresses the four Push-Pull dependency states (`Clean`, `Maybe-Dirty`, `Computing`, `Verified`) into 2 bits per node. A single 64-byte cache line holds **256 node states**, keeping Push-phase dirty propagation almost entirely L1-resident with linear sequential scans.
- **Tag/Data separation (MultiArrayList layout)**:
  - AST nodes, HIR nodes, `BodyIr` nodes, and `SemanticPool` type definitions store 1-byte `RawTag(u8)` tags in one contiguous array and fixed-width 8-byte `Data` payloads (typically two `u32` operands) in a parallel array.
  - Variable-length payloads (parameter lists, struct fields, call arguments, match arms) flatten into a shared `ExtraData: [u32]` slab; primary arrays store only `(start_index, len)`.
  - Eliminating Rust enum discriminant and struct alignment padding shrinks per-node memory footprint by **30%–50%**.
- **Cold side tables**: Source spans (`SpanMap`, storing offsets relative to each top-level item to guarantee Stage 4 AST Hash stability), doc comments, diagnostic provenance chains, and debug symbol records live in separate cold side tables indexed by node ID, touched only on diagnostics, IDE queries, or debug-info emission.

```text
Hot Path Arrays (Dense, Cache-Line Friendly):
  tags:       [RawTag(u8); N]         -> 64 tags per 64B cache line
  data:       [(u32, u32); N]         -> 8 nodes per 64B cache line (zero padding)
  extra_data: [u32; M]                -> flattened variable-length operands

Cold Side Tables (Touched Only on Error / IDE / DebugInfo):
  span_map:   [RelSpan; N]            -> offsets relative to enclosing top-level item
  provenance: [OriginRec; N]          -> macro / instantiation / doc-comment metadata
```

#### Concrete Memory Footprint Comparison (Per Semantic Node)

| Representation Strategy | Typical Node Size | Cache-Line Density (64B) | Cold Metadata Impact |
|---|---|---|---|
| Legacy Rust `enum` tree (`Box<Expr>` + `Span` + `Vec`) | 48–72 B + separate heap allocations | ~1 node per cache line (with pointer chases) | `Span` and provenance pulled into every hot traversal |
| DOD SoA (`1B RawTag` + `8B Data` + cold `SpanMap`) | **9 B** on hot arrays + dense `ExtraData` slice | **64 tags** or **8 payloads** per cache line | Zero cold metadata loaded unless an error or IDE query triggers |

#### Worked `ImportTable` Relocation Trace Across Workspaces

Consider a reusable library image `math_core.flimg` loaded in two completely different workspaces where its module ordinal is `3` in Workspace A and `47` in Workspace B:

1. Every internal type, expression, and `BodyIr` reference inside `math_core.flimg` has MSB `0`, indexing solely into `math_core.flimg`'s own local arrays—zero bytes need patching regardless of whether the module ordinal is `3` or `47`.
2. Any reference to an upstream declaration (for example, `builtin.types.u64` or a trait from `std`) has MSB `1` and points to slot `k` in `math_core.flimg`'s small `ImportTable`.
3. On load, the compiler validates each `ImportTable[k]` entry against the loaded upstream module's 128-bit content hash and binds a tiny in-memory side vector `resolved_imports[k]`—activating tens of thousands of cross-module handles in microseconds without touching a single byte of the read-only `mmap` pages.

### 3. CSR Reverse Dependency Graph with Single-Edge High-Bit Inlining

Reverse dependency edges used during the Push phase avoid storing a separate heap-allocated `Vec<NodeId>` per node (eliminating tens of thousands of tiny allocation headers and pointer chases):

- At static compaction or phase boundaries, edges pack into **Compressed Sparse Row (CSR)** format: one contiguous `offsets: [u32]` array and one contiguous `edges: [u32]` array.
- **Single-edge high-bit inlining**: Because a large fraction of nodes in real dependency graphs have exactly one reverse dependent, setting the MSB of an `offsets` slot signals that the low 31 bits store the **sole target `NodeId` directly inline**, eliminating an entire indirection and cache miss into `edges`.

```text
offsets[node]:
  MSB == 1  ->  sole reverse dependent is (offsets[node] & 0x7FFF_FFFF)   [0 extra loads]
  MSB == 0  ->  slice edges[offsets[node] .. next_offset]                 [sequential CSR scan]
```

### 4. Two-Tier `Term` Interning and Thread-Local Bump Arenas

To deliver **`O(1)` structural equality (`TermId(u32) == TermId(u32)`), 4-byte `Copy` handles, and zero-contention multi-threaded elaboration** simultaneously, `Term` storage splits across two lifetimes:

1. **Ephemeral thread-local Bump Arena (never persisted)**:
   - All per-function bidirectional elaboration state—active inference variables, wait queues, candidate transactions, temporary local `Term`s, CFG analysis, and register allocation—allocates linearly inside the worker thread's private Bump Arena.
   - Once the function freezes its read-only `BodyIr` and `FnVerificationSummary` verification certificate, the thread resets its arena cursor to zero in **`O(1)`**—zero heap fragmentation, zero reference counting, and zero recursive `drop_glue` tree walks.
2. **Cross-boundary frozen pool (64-way sharded concurrent interner)**:
   - Only canonical `FrozenTerm` values that cross function or module boundaries enter the process-wide concurrent interner, sharded by `hash & 63` to guarantee structural uniqueness with minimal lock contention.
   - When writing a module image to disk, only the frozen `Term`s actually referenced by that module compact into a module-local `TermSection` (external references route through `ImportTable`), avoiding any serialization of unrelated workspace types.

---

## 2. Isomorphic Persistence and Zero-Copy `mmap` Specification

### 1. 4KB Page-Aligned Immutable Images and Rust Memory-Safety Invariants

Every package or module `.flimg` persistence image is partitioned on 4KB OS page boundaries so hot and cold sections never share physical pages:

```text
+-----------------------------------------------------------------------+  0x0000 (4KB aligned)
| Header + Per-Section / 64KB Chunk Fast Checksum Table (blake3 / xxh3) |
+-----------------------------------------------------------------------+  4KB aligned
| ImportTable (128-bit Target Module Hash + Stable Decl Fingerprints)   |
+-----------------------------------------------------------------------+  4KB aligned
| Static SwissTable Indices (ExportSlot / ImplSlot Control + Slots)     |
+-----------------------------------------------------------------------+  4KB aligned
| Hot SoA Sections: RawTag[] | Data[] | ExtraData[] | TermSection       |
+-----------------------------------------------------------------------+  4KB aligned
| String Pool (UTF-8 Slices)                                            |
+-----------------------------------------------------------------------+  4KB aligned
| Cold Side Tables: Rel SpanMap | Doc Comments | Provenance | Debug     |  <- Demand-paged only
+-----------------------------------------------------------------------+     on error/IDE/debug
```

Four strict Rust safety and OS-performance invariants govern `mmap` access:

| Safety / Performance Invariant | Failure Mode Prevented | Mandatory Mechanism |
|---|---|---|
| **Never overwrite a mapped file in place** | Concurrent truncation or overwrite of a read-only `mmap` slice triggers `SIGBUS` (Undefined Behavior in Rust) | Content-addressed filenames (`<hash>.flimg`) written to a same-directory temporary file and published via atomic `rename`, ensuring every mapped inode is permanently immutable |
| **Zero invalid enum discriminant UB** | Casting raw `mmap` bytes directly to `&[RustEnum]` causes immediate UB on corrupted or unknown bit patterns | Every persisted array element is a padding-free `#[repr(C)]` Pod type; tags are stored strictly as `#[repr(transparent)] struct RawTag(u8)` (all 256 bit patterns valid in Rust) and decoded explicitly on read |
| **Preserve OS demand paging via chunked checksums** | Running full-file software SHA-256 on startup forces the OS to page in every cold section and burns CPU | Header stores lightweight metadata plus a **per-Section / per-64KB-chunk fast checksum table (`blake3` / `xxh3`)**, verifying cold pages lazily only upon first touch |
| **Zero raw pointers or process-local IDs** | Address-space layout randomization (ASLR) or module load-order shifts corrupt cross-session loads | Exclusively `1+31` local/import handles, relative byte offsets, and 128-bit content hashes |

```rust
// Safe zero-copy decoding pattern over mapped &[RawTag] bytes (never transmute to Rust enum):
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct RawTag(pub u8);

pub fn decode_node_kind(raw: RawTag) -> Result<NodeKind, CorruptImageErr> {
    NodeKind::try_from(raw.0).map_err(|_| CorruptImageErr::UnknownTag(raw.0))
}
```

### 2. Deterministic Contract for On-Disk Static SwissTables

Hot lookup indices—`ExportSlot(Module, Name)` and `ImplSlot(TraitID, TypeHeadID)`—persist their control-byte arrays and dense slot arrays directly in SwissTable layout. On cold start, lookups execute SIMD control-byte probing directly over read-only `mmap` pages with **zero startup hash-table reconstruction**:

- **Fixed-seed deterministic hashing**: Process-randomized hashers (`RandomState`) are strictly forbidden in persisted tables. All persisted tables use a fixed-seed deterministic fast hash (such as fixed-seed `xxh3`, `rapidhash`, or `FxHash`).
- **Process-independent physical keys**: Dynamic process-allocated `Symbol(u32)` or session-local `DefId` integers must never serve as persisted table keys:
  - Static `ExportSlot` tables probe using the deterministic 64-bit hash of the **UTF-8 symbol byte slice**, confirming matches against the persisted string-pool slice.
  - Static `ImplSlot` tables key directly on **`(StableDefHash128(Trait), StableDefHash128(TypeHead))`**.

#### Worked Zero-Copy SIMD Probe Trace on a Mapped `.flimg`

When a downstream module resolves `std.collections.Vec` against a mapped read-only `std.flimg` image:

1. Compute the deterministic 64-bit hash `h = fixed_hash("Vec")` and split into group index `h1 = h >> 7` and 7-bit control tag `h2 = (h & 0x7F) as u8`.
2. Load a 16-byte SIMD vector directly from the `mmap`-resident control-byte array at `ctrl[group_offset]`—no heap allocation and no deserialization loop occur.
3. Compare all 16 control bytes in parallel against `h2`; for each matching lane `k`, verify the slot's string-pool offset slice equals `"Vec"`.
4. Read the `1+31` handle directly from the matched slot and return the `ExportSlot` target in `O(1)`—touching only the hot index page while leaving all unrelated module bodies unpaged on disk.
5. On a negative lookup (matching an `EMPTY` control byte `0x80`), record the negative dependency on `ExportSlot(module, name)` without touching any declaration payload pages.

### 3. Persistence Granularity: Phased Evolution Without Premature LSM Complexity

Empirical measurements show that the entire Flurry sysroot (all 6 builtin packages spanning 163 source files) occupies only **~2.67 MB** as a complete `ElaboratedBase` (averaging **~16 KB per module**), while a typical user-edited module ranges from a few KB to tens of KB—taking under **0.1 ms** to write cleanly and publish via atomic `rename`.

- **Phase 1 (default architecture — minimal complexity, maximum reliability)**:
  - Combine a **read-only aggregated `mmap` baseline for closed upstream packages** (such as the sysroot `.flimg` image, incurring zero write amplification) with **per-module immutable `.flimg` files** atomically replaced for the actively edited package.
  - Omit Overlay Maps, Delta Journals, and background Compaction threads so every lookup path stays single-step, race-free, and easy to audit.
- **Phase 2 (strictly demand-driven future extension)**:
  - Introduce an append-only delta log and background compaction **only** if future 100 MB+ global CSR reverse dependency graphs demonstrably bottleneck on write amplification in real profiling.

---

## 3. Runtime vs. Persistence Layout Mapping Summary

| Data Category | In-Memory Runtime Layout | On-Disk Persistence Layout | Primary Engineering Benefit |
|---|---|---|---|
| **Dependency state bits** | 2-bit compact bitmap indexed by `NodeId` | Persisted as a contiguous block or rebuilt rapidly from fingerprints | 256 nodes per 64B cache line; branch-free sequential Push scans |
| **AST / HIR / signatures / function `BodyIr`** | SoA (`1B RawTag` + `8B Data` + `ExtraData`) + `1+31` position-independent handles | 4KB page-aligned immutable content-addressed `.flimg` via zero-copy `mmap` | Eliminates padding and recursive heap deep copies; zero decode cost and OS demand paging on cold start |
| **Slot indices (`ExportSlot` / `ImplSlot`)** | Fixed-seed control-byte-separated compact hash tables | Static SwissTable persisted verbatim (UTF-8 / 128-bit stable keys) | Zero startup rebuild latency; direct SIMD probing over read-only mapped pages |
| **Reverse dependency edges** | CSR contiguous arrays + single-edge MSB inlining | Contiguous CSR blocks persisted directly; cross-module edges via `ImportTable` | Eliminates scattered per-node `Vec` heap headers; high sequential memory throughput |
| **Cold metadata (`SpanMap` / comments / provenance)** | Parallel side tables (item-relative offsets) | Separate cold Section paged in only on diagnostics or IDE queries | Preserves Stage 4 AST Hash stability; zero hot-path cache pollution |
| **Intra-body inference & solver state** | Thread-local linear Bump Arena | **Not persisted** (cursor reset to 0 on function completion) | Eliminates resident heap bloat; naturally enables lock-free per-function parallelism |

---

## 4. Module-Level and Function-Level Lock-Free Parallel Scheduling

Unidirectional package isolation, position-independent `1+31` handles, read-only `mmap` upstream images, and thread-local bump arenas unlock three nested tiers of lock-free parallelism:

```mermaid
flowchart TD
    A["Tier 1: Package Wave Parallelism (Tarjan SCC DAG)"] --> B["Tier 2: Parallel Module Frontend (Stages 3-5, ExportSlot/ImplSlot)"]
    B --> C["Freeze Read-Only Public Headers & Slot Views"]
    C --> D1["Worker 1 [Bump Arena]<br/>UnitElab + fcu_verify -> Reset O(1)"]
    C --> D2["Worker 2 [Bump Arena]<br/>UnitElab + fcu_verify -> Reset O(1)"]
    C --> D3["Worker N [Bump Arena]<br/>UnitElab + fcu_verify -> Reset O(1)"]
    D1 --> E["Deterministic Canonical-Order Diagnostic & Artifact Merge"]
    D2 --> E
    D3 --> E
```

1. **Package-wave parallelism**: Tarjan SCC condensation collapses mutually visible packages into an acyclic DAG, compiling all independent packages within the same topological wave concurrently.
2. **Module-level parallel front end**: Within a single package, all modified `.fl` files execute Stages 3–4 (lexing, local macro expansion, local re-parsing, relative `SpanMap` construction, and dual `HeaderAstHash`/`BodyAstHash`) plus `ExportSlot`/`ImplSlot` header construction in parallel, followed by parallel per-module HIR lowering (Stage 5).
3. **Function-level lock-free elaboration and verification**:
   - Once a module's public interface headers (`HeaderHirHash`, public signatures, struct layouts, and `ImplSlot` tables) are frozen into a read-only view, **every function body's `UnitElab` across the entire package dispatches to the worker thread pool with zero cross-body write contention**. Each worker runs inside its own thread-local Bump Arena, emits a self-contained immutable function `BodyIr` segment, and resets its cursor to zero.
   - Because public interfaces explicitly declare memory-effect and reachability contracts, **`fcu_verify` (`flow` / `purity` / `cleanup`) sinks directly into each function's parallel work unit**, emitting `FnVerificationSummary` in place and eliminating single-threaded whole-package scans and deep clones.
   - All collected diagnostics and emitted artifacts are re-sorted strictly by canonical declaration order before output, guaranteeing 100% deterministic builds regardless of worker thread count (`-j`).

---

## 5. Deployed Pure-FCU Architecture Summary

The legacy `nir::Package` representation and hand-written `nir::codec` serialization pipeline have been fully retired. The DOD layouts, thread-local bump arenas, two-tier `SemanticPool` interning, flat SoA `BodyIr`, on-demand `FnVerify`, and 4KB page-aligned zero-copy `.flimg` persistence specified in this document are unified across the pure-FCU workspace crates (`semantic_pool`, `body_ir`, `fcu`, `comptime_vm`, `fcu_ptc`, `fcu_tyres`, `fcu_elab`, `fcu_verify`, `fcu_iir`).

### Mandatory Verification Checklist for `.flimg` Loaders and Parallel Passes

Before any new section, index table, or parallel pass ships on top of this layout, it must satisfy six concrete verification gates:

1. **Alignment & Pod audit**: Every persisted slice element derives/implements `#[repr(C)]` with zero implicit padding bytes and zero unvalidated Rust enum discriminants (`RawTag(u8)` only).
2. **Atomic publish audit**: Every `.flimg` write goes to a sibling temporary file in the same directory, flushes, and publishes via atomic `rename`; zero paths open an existing `.flimg` with write flags.
3. **Chunked integrity audit**: Loading an image verifies header magic/version and validates per-section / 64KB chunk checksums lazily upon first touch without forcing full-file page faults on untouched cold sections.
4. **Deterministic hash audit**: Every persisted SwissTable uses fixed-seed deterministic hashing and process-independent physical keys (UTF-8 slices or 128-bit stable hashes), verified across distinct process invocations and differing module load orders.
5. **Arena isolation audit**: Every parallel `UnitElab` and `fcu_verify` task resets its thread-local Bump Arena cursor to zero upon completion with zero surviving arena pointers in frozen `BodyIr` or `FnVerificationSummary`.
6. **Thread-count determinism audit**: Compiling the same workspace with `-j 1`, `-j 4`, and `-j 16` produces byte-identical diagnostic ordering and semantically identical `.flimg` and object outputs.

For complete crate-level contracts, handle tables, and migration records, see [FCU Architecture Overview and Roadmap](fcu-architecture/00-overview-and-roadmap.md).

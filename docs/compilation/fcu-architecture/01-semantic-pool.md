# 01 — `SemanticPool` and Two-Layer Type Representation Specification

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/compilation/fcu-architecture/01-semantic-pool.md)

> **Architectural Role**: This specification defines `SemanticPool`—the low-level semantic interning kernel of the Flurry Compilation Unit (FCU) architecture—together with its unified 32-bit handle encoding, zero-special-case Structure-of-Arrays (SoA) layout for all 62 `Term` variants, two-layer runtime-dependent type representation (`TypeRef { core, env }`), ephemeral inference boundary (`InferenceArena` → `TermId`), and `nir::Package`-free read-only interfaces for `ptc`, `layout`, and `type_id`.
>
> **Target Metrics**: Drive `luna check` on `complex/flurry` from `22.51s / 8.06 GB RSS` down to **`<= 1.1s / <= 500 MB` (cold build)** and **`<= 150 ms` (single-leaf dirty incremental build)**, while completely eliminating `nir::program::Package`.
>
> **Authoritative Semantic Boundaries**: Strictly adheres to [`AGENTS.md` §5](../../../AGENTS.md), [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md), and [`docs/compilation/runtime-dependent-types.md`](../runtime-dependent-types.md).
>
> **Companion Specifications**: [`00-overview-and-roadmap.md`](00-overview-and-roadmap.md) (FCU architecture overview & migration milestones), [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) (`Fcu`, `PerThread`, `UnitElab`, `AnalUnit`, `DeclId`), [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) (`BodyIr` and direct-execution Comptime VM), and [`04-downstream-no-package.md`](04-downstream-no-package.md) (`FnVerify`, `Iir`, CGU, and `.flimg`).

---

## 1. Current-State Diagnosis: Why Legacy `nir::Term` Is the Root Bottleneck of CPU and Memory

A full white-box audit of legacy `compiler/nir/src/types.rs`, `compiler/type_resolution/`, `compiler/ptc/`, and `compiler/elaboration/src/program/{generated_functions.rs,open_functions.rs}`—corroborated by the historical 2026-12-05 elaboration profiling baseline—identifies five coupled structural root causes behind the compiler's memory footprint and wall-clock latency.

### 1.1 Root Cause 1: Uninterned Recursive Heap Trees (`nir::Term`)

In the legacy representation, `nir::Term` is a recursive Rust enum owning its children directly on the heap via `Box<Term>` and `Vec<Term>`. On 64-bit targets:

- `std::mem::size_of::<nir::Term>()` reaches **48–56 bytes** per node even for trivial primitives such as `u8`, `bool`, or `void`, because enum size is governed by its largest inline variant.
- Every unary wrapper (`Optional`, `Pointer`, `Lift`, `ComptimeFunction`, `PureFunction`, `UnsafeFunction`) allocates an independent `Box<Term>` (**64-byte allocator chunk** after alignment and metadata rounding).
- Every variadic or composite node (`Nominal`, `NormalForm`, `Function`, `Tuple`, `Record`, `ErrorResult`, `Computation`) allocates a `Vec<Term>` carrying **48–56 bytes per element plus a 16-byte heap chunk header**.
- A single occurrence of a ubiquitous standard-library type such as `Vec<u8, DefaultAllocator, DefaultAllocator.default>` occupies **~280 bytes** across multiple scattered heap allocations.

Because `nir::Term` is neither globally interned nor handle-addressed, every semantic subsystem holds owned clones of complete subtrees: `Expr.ty`, `Local`, `Function.signature`, `InstanceKey`, `InferenceContext`, `ptc::Terms`, and **19 whole-package `nir::Package::clone()` passes**. Under compilation of `complex/flurry`, this produces millions of redundant deep copies:

- `malloc` / `free` / `memcpy` consume **>20% of hot-path CPU cycles** and inflate kernel page-fault overhead (`sys` time).
- Structural equality (`Term::eq`) and `memcmp` across pointer-chased heap nodes account for **>10% of cold-path last-level cache (LLC) misses**.
- Recursive `Drop` glue (`drop_in_place::<nir::Term>`) fragments instruction caches, accounting for **>8% of L1i misses**.

```text
Legacy nir::Term heap topology (per reference, ~280 B across 4+ heap chunks):
  Expr.ty [56 B] --ptr--> Vec<Term> header [16 B]
                            ├── [0] Primitive(U8) [56 B]
                            ├── [1] Nominal(DefaultAllocator, []) [56 B]
                            └── [2] Runtime(Global) [56 B]
  (Duplicated at every Expr, Local, Signature, InstanceKey, PTC node, and Package clone)

SemanticPool topology (49 B interned once globally + 8 B Copy handle per reference):
  Expr.ty = TypeRef { core: TermId(0x0000_12A4), env: RuntimeEnvId(0) }  [8 B, Copy, no Drop]
                                    │
                                    ▼ (read-only SoA chunk, shared across all threads & units)
  tags[idx] = Nominal (1 B) | data[idx] = extra_off (4 B) -> [Decl(Vec), 3, U8, DefaultAlloc, DefaultAllocDefault]
```

### 1.2 Root Cause 2: Call-Site `RuntimeId` Contaminating `OpenInstance` Keys (~2% Cache Hit Rate)

Legacy `generated_functions::InstanceKey` (`compiler/elaboration/src/program/generated_functions.rs:6-11`) embeds call-site `Term::Runtime(RuntimeId { instance, local })` and caller-local `Rigid` parameters directly inside `declaration_inputs` and `signature`.

Consider an idiomatic Flurry program that uses allocator-parametric containers with `quote .allocator`:

```flurry
-- Two distinct call sites invoking the same open method with local allocators
fn parse_header(buf: *std.collections.Vec<u8, .A = Arena, .allocator = a1>) -> !std.mem.AllocErr void
where
    quote a1: lift *Arena,
{
    buf.push(0x0A)!;
}

fn parse_body(buf: *std.collections.Vec<u8, .A = Arena, .allocator = a2>) -> !std.mem.AllocErr void
where
    quote a2: lift *Arena,
{
    buf.push(0x0D)!;
}
```

Every call to a container method carrying `quote .allocator` (`Vec.push`, `String.push_str`, `JsonDoc.parse`) carries a distinct caller-specific `RuntimeId { instance, local }`. Even when the callee's elaborated semantics depend only on the allocator *type* (`Arena`) and the fact that a single non-global runtime dependency is passed, the distinct `RuntimeId` values cause a hash miss in `InstanceKey` at almost every call site. Measured hit rates collapse to **~2%**, forcing the compiler to re-elaborate, re-typecheck, and re-verify the exact same container methods dozens to hundreds of times within a single package.

### 1.3 Root Cause 3: Global Atomic Allocation and Copy-on-Write `BTreeMap` in `InferenceContext`

Legacy `type_resolution::InferenceContext` allocates fresh metavariable IDs (`MetaId`) through a process-wide `AtomicU64` (introducing cross-core cache-line bouncing under parallel elaboration) and stores unification state in `Arc<BTreeMap<MetaId, Variable>>`. Whenever overload resolution, trait-impl matching, or coercion probing enters a speculative branch via `trial()`, the first write triggers `Arc::make_mut`, cloning the entire `BTreeMap` in O(V) time and heap-allocating new tree nodes. Furthermore, `InferenceTerm::Stable(Term)` embeds owned `nir::Term` trees, compounding tree-cloning costs on every substitution step.

### 1.4 Root Cause 4: Tight Coupling of `ptc`, `layout`, and `type_id` to `&nir::Package`

Three core semantic engines are structurally bound to the monolithic `&nir::Package` container:

- **Type proposition solver (`ptc`)**: `ptc::Terms` rebuilds a `HashMap<Term, usize>` from scratch on every query and deep-copies every subterm into its E-graph; `DeclarationTheory::from_package_metered` linearly traverses and copies declaration contracts across the entire package.
- **Layout computation (`layout`)**: `PackageLayoutWorld` performs `O(N)` linear scans across `package.structs`, `package.normal_forms`, and `package.implementations` with no shared cache indexed by canonical `TermId`.
- **ABI digest computation (`type_id`)**: `PackageTypeIdWorld` similarly scans `package` slices linearly and recomputes Merkle SHA-256 hashes over identical composite types across compilation units.

This coupling blocks parallel per-function elaboration, forces artificial synchronization barriers to materialize monolithic `nir::Package` snapshots, and makes fine-grained incremental invalidation impossible.

### 1.5 Root Cause 5: Disconnected Serialization and In-Memory Representation

Legacy hand-written `nir::codec` recursively serializes and deserializes `nir::Term` trees to and from disk. On every cold compilation, the compiler must decode and heap-reconstruct every term from upstream sysroot and library packages (`builtin`, `meta`, `build`, `attrs`, `std`, `json_kit`) before analyzing a single line of user code. Because on-disk records do not share the in-memory SoA layout, zero-copy `mmap` mounting and OS demand paging are impossible.

### 1.6 Summary of Architectural Remedies

`SemanticPool` eliminates all five root causes simultaneously through four mutually reinforcing mechanisms:

| Legacy Root Cause | Measured Bottleneck | `SemanticPool` Architectural Remedy | Specification Section |
|---|---|---|---|
| Uninterned recursive `nir::Term` heap trees | >20% alloc/copy cycles, >10% LLC misses, >8% L1i `Drop` misses, ~280 B per `Vec` type | Unified 32-bit `Copy` handles (`TermId`, `TypeRef`), global pre-interning (`0..64`), lock-free sharded SoA chunked storage | §2, §3, §4 |
| Call-site `RuntimeId` in `InstanceKey` | ~2% open-function cache hit rate, 10x–20x redundant elaboration | Two-layer `TypeRef { core, env }` + alpha-canonical `OpenInstanceKey` preserving `RuntimeGlobal` and alias equivalence | §5 |
| `AtomicU64` + CoW `Arc<BTreeMap>` in inference | Cross-core contention + O(V) `trial()` tree clones | Per-`UnitElab` `InferenceArena<'bump>` with 8-byte `undo_log` rollback and single-pass `freeze` barrier | §6 |
| `ptc` / `layout` / `type_id` coupled to `&nir::Package` | O(N) package scans, full theory clones, `Context` L1i thrashing | Narrow read-only `PtcWorld` / `LayoutWorld` / `TypeIdWorld` traits over `TermId` + sharded `Fcu` caches | §7 |
| Recursive `nir::codec` deserialization | High cold-start latency, impossible dirty-leaf <=150 ms | `1+31` position-independent disk handles + two-partition `.flimg` zero-copy `mmap` + static SwissTable probing | §2.4, §3.3 |

Because every higher layer of the FCU architecture stores handles rather than heap trees, `SemanticPool` forms the single foundational layer beneath the other three specifications:

```text
+------------------------------------------------------------------------------+
| 04-downstream-no-package.md: FnVerify, Iir, CGU codegen, .flimg persistence  |
+------------------------------------------------------------------------------+
| 03-body-ir-and-comptime.md:  BodyIr (flat handle IR), direct Comptime VM     |
+------------------------------------------------------------------------------+
| 02-fcu-and-concurrency.md:   Fcu, PerThread, UnitElab, DepGraph, AnalUnit    |
+------------------------------------------------------------------------------+
| 01-semantic-pool.md (THIS):  SemanticPool, TypeRef, OpenInstanceKey,         |
|                              InferenceArena, PtcWorld/LayoutWorld/TypeIdWorld|
+------------------------------------------------------------------------------+
```

---

## 2. Unified 32-Bit Handle System and Bit Encoding

### 2.1 Public Handle Types Shared Across All Four Specifications

Every core semantic handle is a `#[repr(transparent)]` 32-bit Plain Old Data (Pod) integer (`Copy + Eq + Hash + Ord`, zero heap allocation, trivial no-op `Drop`). Composite handles `ExtraSlice` and `TypeRef` are padding-free `#[repr(C)]` 64-bit Pod structs that pass directly in a single general-purpose 64-bit register on x86-64 and AArch64:

```rust
/// Immutable canonical type/value core handle interned in `SemanticPool`.
/// Never contains call-site local `RuntimeId` or ephemeral `MetaId`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TermId(pub u32);

/// Optional `TermId` (`NONE = u32::MAX`, zero extra bytes over `TermId`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptTermId(pub u32);

/// Immutable UTF-8 symbol/literal handle interned in the `SemanticPool` string pool (`EMPTY = 0`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymId(pub u32);

/// Optional `SymId` (`NONE = u32::MAX`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptSymId(pub u32);

/// Runtime environment substitution vector handle interned in `SemanticPool`.
/// `EMPTY = 0` covers 95%+ of types that have no local runtime holes.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeEnvId(pub u32);

/// Dense whole-program declaration handle within an `Fcu`
/// (replaces legacy 16-byte `DeclarationId { package: u64, local: u32 }`).
/// Deterministic allocation rules are specified in `02-fcu-and-concurrency.md`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeclId(pub u32);

/// Optional `DeclId` (`NONE = u32::MAX`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptDeclId(pub u32);

/// Canonical global runtime singleton identity (e.g., `std.mem.DefaultAllocator.default`,
/// module-level `static` items). Unique and deterministic across all call sites and threads,
/// so it is admitted directly inside immutable core `TermId` nodes.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GlobalRuntimeId(pub u32);

/// Handle to a contiguous variable-length `[u32]` payload within its owning 16K chunk
/// or read-only `mmap` image (8 bytes, `Copy`, zero padding).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExtraSlice {
    /// Relative `u32` offset within the chunk or image; fixed to `0` whenever `len == 0`.
    pub start: u32,
    /// Number of `u32` words in the payload.
    pub len: u32,
}

/// Complete semantic type reference: immutable holed core + reference-side runtime substitution
/// (8 bytes, `Copy`, zero padding).
/// `PartialEq`/`Eq`/`Hash` compare BOTH `core` and `env`: sharing `core` never implies full
/// type equality!
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeRef {
    pub core: TermId,
    pub env: RuntimeEnvId,
}

/// Valid tag-column element for zero-copy `mmap` images.
/// All 256 bit patterns are valid in Rust, eliminating invalid-discriminant UB on untrusted/raw bytes.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RawTag(pub u8);

/// Semantic domain sort (distinct from surface Flurry types), semantically identical to legacy `nir::Sort`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sort {
    Type = 0,
    ComptimeValue = 1,
    Runtime = 2,
}
```

#### Key Design Invariants of the Handle Layer

1. **Zero-overhead `Opt*` niches**: Every `Opt*Id` (`OptTermId`, `OptSymId`, `OptDeclId`) reserves `u32::MAX` (`0xFFFF_FFFF`) as its `NONE` sentinel, keeping size at exactly 4 bytes (`size_of::<OptTermId>() == 4`). In Flurry's own ABI/type-system vocabulary, this guarantees `Type.size_of(TermId) == 4`, `Type.size_of(?TermId) == 4`, and `Type.size_of(TypeRef) == 8`.
2. **Total validity of `RawTag(u8)` for zero-copy `mmap`**: Unlike a Rust `#[repr(u8)] enum`—where loading an unvalidated byte outside the declared discriminant set from a memory-mapped file would immediately trigger Undefined Behavior—`RawTag(pub u8)` makes all 256 byte values valid Rust values. Semantic validation of mounted `.flimg` sections checks tag bounds cleanly without risking UB even on corrupted disk images.
3. **Strict `TypeRef` equality contract**: Deriving `PartialEq`, `Eq`, and `Hash` over both fields enforces at the Rust type level that two `TypeRef` values sharing a `core: TermId` but differing in `env: RuntimeEnvId` never compare structurally equal. A `TermId` alone represents a *template core* (suitable for layout caching or closed types when `env == RuntimeEnvId::EMPTY`), whereas a `TypeRef` represents a *complete semantic type at a specific use site*.
4. **Canonical `ExtraSlice` empty representation**: Whenever `len == 0`, `start` MUST be set to `0`. This ensures bitwise-identical hashes and equality checks for empty slices without special-casing `len == 0` in every caller.

#### Handle ABI & Sentinel Quick Reference

| Handle Type | Size / Align | Representation | Sentinel / Reserved Value | On-Disk `.flimg` Counterpart |
|---|---|---|---|---|
| `TermId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | `0..64` pre-interned; `0xFFFF_FFFF` unused | `DiskTermId` (`1+31`) |
| `OptTermId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | `NONE = 0xFFFF_FFFF` | `DiskOptTermId` |
| `SymId` / `OptSymId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | `EMPTY = 0`, `NONE = 0xFFFF_FFFF` | `DiskSymId` (`1+31`) |
| `RuntimeEnvId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | `EMPTY = 0` | `DiskRuntimeEnvId` (`1+31`) |
| `DeclId` / `OptDeclId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | `NONE = 0xFFFF_FFFF` | `DiskDeclId` (`1+31`) |
| `GlobalRuntimeId` | 4 B / 4 B | `#[repr(transparent)]` `u32` | Deterministic singleton index | Relocated via global-origin table |
| `ExtraSlice` | 8 B / 4 B | `#[repr(C)] { start: u32, len: u32 }` | `len == 0 => start == 0` | Relative slice within image `ExtraSection` |
| `TypeRef` | 8 B / 4 B | `#[repr(C)] { core: TermId, env: RuntimeEnvId }` | `env == 0` for closed types | `(DiskTermId, DiskRuntimeEnvId)` |
| `RawTag` | 1 B / 1 B | `#[repr(transparent)]` `u8` | Active `0..=71` (tags `10`, `29` reserved; `72..=255` reserved) | Stored directly in `TermSection.tags` |
| `Sort` | 1 B / 1 B | `#[repr(u8)]` enum | `0=Type`, `1=ComptimeValue`, `2=Runtime` | Packed 2-bit slots in `Function`/`TypeCore` |

### 2.2 Runtime 32-Bit Bit Encoding: `1+31` Paged Virtual Address Space

While preserving the 4-byte zero-overhead `?TermId` niche (`Type.size_of(TermId) == 4`, `Type.size_of(?TermId) == 4`, `Type.size_of(TypeRef) == 8`), `TermId` adopts a **`1+31` paged virtual address space**. This layout supersedes the earlier `8+24` `[lane:8 | idx:24]` partitioning and permanently eliminates three hard scalability ceilings of `8+24`:

- the 16.77M-term per-lane ceiling (`2^24`),
- the 127-upstream-image ceiling (`lane 128..254`), and
- the global 4 GiB `extra` offset overflow hazard.

```text
31  30                                                0
+---+-------------------------------------------------+
| 0 | 0..64 Pre-interned | 64..2^31 Local writable    |
|   | constants/prims    | 16K-chunked Slab           |
+---+-------------------------------------------------+
| 1 | 2^31..2^32-2 Read-only mmap .flimg contiguous   |
|   | virtual mount space                             |
+---+-------------------------------------------------+
  0xFFFF_FFFF = Unencoded null niche (zero-cost ?TermId null)
```

| Virtual Address Range | Space Ownership | Capacity | Operational Details |
|---|---|---|---|
| `0x0000_0000..0x0000_0040` (`0..64`) | **Global pre-interned constants / primitives** | 64 entries | Single-instruction zero-memory-access `raw < 64` O(1) classification (see §2.3). |
| `0x0000_0040..0x8000_0000` (`64..2³¹`) | **Local writable 16K-chunked Slab** | 2.14 billion entries (131,072 chunks) | Fixed `CHUNK_SHIFT = 14` (16,384 terms/chunk), 2-level lock-free directory (`128 × 1,024`), independent per-chunk `extra` buffer; worker `PoolLocal` claims one exclusive chunk per 16K terms via `AtomicU32`; exact same 31-bit payload width as `DiskHandle`. |
| `0x8000_0000..0xFFFF_FFFF` (`2³¹..2³²-1`) | **Read-only `mmap` `.flimg` mount space** | 2.14 billion entries (unlimited upstream images) | Single-instruction `raw >= 0x8000_0000` classification; each mounted image claims a contiguous virtual interval `[term_base, term_end)` (`len = count - 64`), resolved in O(1) via a 64K coarse-grained directory. |
| `0xFFFF_FFFF` | **Null Niche** | — | Never allocated to any valid term; reused with zero extra bytes by `?TermId`, `?TypeId`, and `OptTermId::NONE`. |

#### Step-by-Step Address Decoding in `1+31` Space

Given any valid `id: TermId` (`raw = id.0`), resolving its backing storage takes at most two predictable branches and zero locks:

1. **Null niche check (only when decoding `OptTermId`)**: `raw == 0xFFFF_FFFF` → `None`.
2. **Bit-31 branch (`(raw & 0x8000_0000) == 0`)**:
   - **Pre-interned fast check**: `raw < 64` → directly indexed from the static pre-interned chunk (slot `0..64`), often answered without touching memory at all for tag/sort/primitive queries.
   - **Local writable slab (`64..2^31`)**:
     - `chunk_idx = raw >> 14` (range `0..131,072`, with chunk `0` holding pre-interned slots `0..64` followed by normal local slots `64..16,384`),
     - `in_chunk = raw & 0x3FFF` (`0..16,383`),
     - Two-level lock-free directory lookup: `l1 = chunk_idx >> 10` (`0..127`), `l2 = chunk_idx & 0x3FF` (`0..1,023`). Loading `dir_l1[l1]` (Acquire) then `dir_l2[l2]` (Acquire) yields the immutable `*const TermChunk` and its companion per-chunk `extra` slice.
     - Because each 16K chunk owns its own independent `extra` buffer, `ExtraSlice.start` is strictly chunk-local, completely preventing 32-bit global `extra` offset exhaustion even across billions of terms.
3. **Mounted read-only `.flimg` branch (`raw >= 0x8000_0000`)**:
   - Compute `mount_off = raw - 0x8000_0000`.
   - Index the 64K coarse-grained mount directory at `page = mount_off >> 16`.
   - In the common case where one mounted image spans the entire 64K page, the directory entry directly yields `img_idx` in **O(1)**; if multiple small images share a 64K page boundary, a 1–3 entry bounded scan over the page's short image span identifies the unique image satisfying `img.term_base <= raw < img.term_end`.
   - The on-disk term index is `disk_idx = (raw - img.term_base) + 64`, which indexes directly into the `mmap`-backed `TermSection` arrays.

#### Concrete Hex-Level Decoding Walkthrough (`1+31` Address Space)

The table below traces four concrete 32-bit handle values through the exact runtime decode path, illustrating zero-branch-miss classification and two-level directory indexing:

| Raw `TermId` / `OptTermId` (hex) | Bit 31 | Branch Taken | Derived Coordinates | Resolved Backing Storage |
|---|---|---|---|---|
| `0x0000_0013` (`19`) | `0` | Pre-interned (`raw < 64`) | `slot = 19` | `TermId::U8` — answered directly without heap/directory traversal |
| `0x0000_402A` (`16,426`) | `0` | Local writable slab (`64..2³¹`) | `chunk_idx = 16,426 >> 14 = 1`, `in_chunk = 42`, `l1 = 0`, `l2 = 1` | `dir_l1[0][1]` → `TermChunk[1]`, slot `42` + chunk `1`'s local `extra` |
| `0x8000_0150` (`2³¹ + 336`) | `1` | Mounted `.flimg` space (`>= 2³¹`) | `mount_off = 336`, `page = 336 >> 16 = 0` → `img` (`term_base = 0x8000_0000`) | `disk_idx = (336 - 0) + 64 = 400` in `img`'s `mmap` `TermSection` |
| `0xFFFF_FFFF` (`u32::MAX`) | `1` | Null niche (checked on `OptTermId`) | — | `None` — zero extra bytes over `TermId` |

#### Cross-Image O(1) / O(log M) Deduplication and `.flimg` v5

- **Structural prefix (`64..structural_end`)**: At mount time, this small prefix is canonicalized once and any newly introduced canonical terms are registered into the unified 64-shard table. Every subsequent `intern` call and sibling image mount hits in **O(1)**.
- **Anchored terms (`structural_end..count`)**: Leveraging the strictly monotonic, mutually disjoint `[decl_base, decl_end)` ranges assigned to mounted images, the interner computes the maximum referenced `DeclId` and maximum mounted child `TermId` of a candidate `TermKey` to pinpoint the **single unique candidate image** in **O(log M)** (binary search over mounted image bounds, or O(1) from the 64K mount directory for child `TermId`s). Only that single image's read-only SIMD SwissTable is probed—completely eliminating O(M) linear scans across mounted images.
- **`.flimg` v5 format upgrades**: Raises the per-image term capacity to `2³¹` (`0x8000_0000`), matching the 31-bit local address space, and widens each `DeclTable` record to **84 bytes/entry**, moving the ABI/builtin symbol index out of the upper 26 bits of `flags` into a dedicated 31-bit field `abi_or_builtin_sym: u32` (`u32::MAX` denotes absence).

```text
Multi-package DAG mounting trace (builtin → std → json_kit → app):
  1. Mount `builtin.flimg`:  decl_range=[0..620),    term_base=0x8000_0000, structural_end=142
       -> 78 structural terms canonicalized (<0.02 ms); 3,400 anchored terms zero-copy mapped (3,478 = 0x0D96 total).
  2. Mount `std.flimg`:      decl_range=[620..3900), term_base=0x8000_0D96, structural_end=410
       -> 346 structural terms canonicalized (<0.05 ms); duplicate `*u8` / `fn(usize) -> void`
          collapse into existing `builtin` / shard TermIds in `std.structural_remap`.
       -> 28,500 anchored terms (`Vec`, `String`, `DefaultAllocator`, ...) zero-copy mapped (28,846 = 0x70AE total).
  3. Mount `json_kit.flimg`: decl_range=[3900..4750), term_base=0x8000_7E44, structural_end=290
       -> 226 structural terms canonicalized; 9,100 anchored terms (`JsonDoc`, `JsonValue`,
          `Vec<JsonValue, ...>`) zero-copy mapped.
  4. Local `app` slab writes start cleanly at `TermId(64)` (`0x0000_0040`) with zero collisions.
```

### 2.3 Global Pre-Interned Table (`TermId(0..64)`, `SymId(0)`, and `RuntimeEnvId(0)`)

Indices `0..64` are populated deterministically during `SemanticPool::new()` into the first 64 slots of `PoolLocal[0]` (chunk 0) and registered into their corresponding `Shard` tables. Every worker thread and every `.flimg` image shares these exact fixed `TermId` values, enabling zero-memory-access equality checks, zero-hash interning fast paths, and invariant disk encoding:

| `TermId` | Constant Name | Legacy `nir::Term` | `RawTag` | `data` |
|---:|---|---|---|---|
| `0` | `TermId::TYPE` | `Primitive(Type)` | `Primitive` | `0` |
| `1` | `TermId::OBJECT` | `Primitive(Object)` | `Primitive` | `1` |
| `2` | `TermId::BOOL` | `Primitive(Bool)` | `Primitive` | `2` |
| `3` | `TermId::CHAR` | `Primitive(Char)` | `Primitive` | `3` |
| `4` | `TermId::STR` | `Primitive(Str)` | `Primitive` | `4` |
| `5` | `TermId::SYMBOL` | `Primitive(Symbol)` | `Primitive` | `5` |
| `6` | `TermId::INTEGER` | `Primitive(Integer)` | `Primitive` | `6` |
| `7` | `TermId::FLOAT` | `Primitive(Float)` | `Primitive` | `7` |
| `8` | `TermId::UNIT` | `Primitive(Unit)` | `Primitive` | `8` |
| `9` | `TermId::VOID` | `Primitive(Void)` | `Primitive` | `9` |
| `10` | `TermId::NEVER` | `Primitive(Never)` | `Primitive` | `10` |
| `11` | `TermId::CONTINUATION` | `Primitive(Continuation)` | `Primitive` | `11` |
| `12` | `TermId::MEMORY_VIEW` | `Primitive(MemoryView)` | `Primitive` | `12` |
| `13` | `TermId::MEMORY_EFFECT` | `Primitive(MemoryEffect)` | `Primitive` | `13` |
| `14..=18` | `I8`, `I16`, `I32`, `I64`, `I128` | `Primitive(I8..I128)` | `Primitive` | `14..=18` |
| `19..=23` | `U8`, `U16`, `U32`, `U64`, `U128` | `Primitive(U8..U128)` | `Primitive` | `19..=23` |
| `24..=25` | `ISIZE`, `USIZE` | `Primitive(Isize / Usize)` | `Primitive` | `24..=25` |
| `26..=29` | `F16`, `BF16`, `F32`, `F64` | `Primitive(F16..F64)` | `Primitive` | `26..=29` |
| `30..=34` | `CLOSURE_CONTEXT_TYPE`, `EFFECT_ROW_TYPE`, `ERROR_ROW_TYPE`, `REACHABILITY_TYPE`, `ANY_TYPE` | 5 domain marker types | `DomainMarker` | `0..=4` |
| `35..=39` | `BV1`, `BV8`, `BV16`, `BV32`, `BV64` | `Primitive(BitVec(1/8/16/32/64))` | `PrimitiveBitVec` | `1/8/16/32/64` |
| `40` | `TermId::VAL_UNIT` | `Term::Unit` | `ValUnit` | `0` |
| `41..=42` | `VAL_FALSE`, `VAL_TRUE` | `Term::Bool(false / true)` | `ValBool` | `0 / 1` |
| `43..=45` | `VAL_INT_0`, `VAL_INT_1`, `VAL_INT_NEG1` | `Term::Integer(0 / 1 / -1)` | `ValIntI32` | `0 / 1 / 0xFFFF_FFFF` |
| `46` | `TermId::VAL_EMPTY_STR` | `Term::String("")` | `ValString` | `SymId::EMPTY` (`0`) |
| `47` | `TermId::VAL_EMPTY_TUPLE` | `Term::TupleValue([])` | `ValTuple` | `0` (`len=0`) |
| `48` | `TermId::VAL_EMPTY_CLOSURE_CTX` | `Term::ClosureContextValue([])` | `ClosureContextValue` | `0` (`len=0`) |
| `49` | `TermId::TY_EMPTY_TUPLE` | `Term::Tuple([])` | `Tuple` | `0` (`len=0`) |
| `50..=51` | `TY_PTR_U8`, `TY_PTR_VOID` | `Pointer(U8 / Void)` | `Pointer` | `19 / 9` |
| `52..=54` | `TY_OPT_USIZE`, `TY_OPT_BOOL`, `TY_OPT_U8` | `Optional(Usize / Bool / U8)` | `Optional` | `25 / 2 / 19` |
| `55..=63` | Reserved slots (future high-frequency primitives) | — | — | — |

Companion global zero sentinels:

- `SymId::EMPTY = SymId(0)` — the canonical empty UTF-8 string `""`.
- `RuntimeEnvId::EMPTY = RuntimeEnvId(0)` — the canonical zero-hole runtime substitution vector.
- `TypeRef::from_closed(core) = TypeRef { core, env: RuntimeEnvId::EMPTY }` — zero-cost constructor for closed types (including all primitives and global-singleton allocator instantiations).

**Reserved slots `55..=63` contract**: Unassigned slots in `55..=63` are reserved for future high-frequency primitives. No runtime interning path may allocate general dynamic terms into `0..64`; dynamic allocation always starts at `PREINTERNED_COUNT = 64`. Any future assignment of slots `55..=63` bumps the `.flimg` format minor/major version so cached images never misinterpret pre-interned IDs.

### 2.4 Persistent `1+31` Position-Independent Handles and Zero-Copy `mmap` Canonicalization Protocol

Following [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md) (§1.1 and §2), persisted `.flimg` files **never** encode process-local thread IDs, chunk numbers, memory addresses, or transient `DeclId`s. Instead, every serialized reference uses a **`1+31` position-independent disk handle** (`DiskTermId`, `DiskDeclId`, `DiskSymId`, `DiskRuntimeEnvId`):

```text
31  30                                                0
+---+-------------------------------------------------+
| 0 | Dense local index within this image             |
|   | (0..64 global pre-interned, 64..N this package) |
+---+-------------------------------------------------+
| 1 | Index into this image header's ImportTable      |
|   | (bound to upstream 128-bit content hash)        |
+---+-------------------------------------------------+
```

#### Global Uniqueness Across Multiple `.flimg` Images (Zero Duplicate `TermId`s, Zero-Copy Hot Data)

Flurry's package dependency graph is a strict **directed acyclic graph (DAG)**:

```text
builtin ─▶ meta ─▶ build ─▶ attrs ─▶ std ─▶ json_kit ─▶ app
```

When emitting a `.flimg` artifact, the serializer topologically orders the package's `TermSection` into two contiguous partitions:

1. **`[64 .. structural_end)` — Purely Structural / Unanchored Terms**:
   - Every term whose transitive leaf closure consists exclusively of pre-interned primitives or declarations imported from upstream packages (e.g., `*u8`, `?usize`, `fn(usize) -> void`, `*std.mem.Layout`).
   - Because two sibling packages `A` and `B` (neither depending on the other) can independently synthesize the same structural term (such as `fn(*u8, usize) -> bool`), these terms could collide if mounted directly without canonicalization.
   - In practice, this prefix is tiny: typically **200–1,000 entries per package**. At mount time, the loader canonicalizes only this prefix once through `SemanticPool::intern_term` (latency **`< 0.1 ms`**) and records the live `TermId` mapping in a compact read-only side table `structural_remap: Box<[TermId]>`.
2. **`[structural_end .. total_terms)` — Package-Anchored Terms**:
   - Every term that transitively references **at least one declaration `DeclId` defined by this package** (e.g., `JsonDoc`, `JsonValue`, `Vec<JsonValue, ...>`, this package's function signatures, nominal fields, and comptime call residuals).
   - This partition represents **90%–95%** of a package's entire `TermSection`.
   - **Mathematical Non-Collision Theorem**: Because the package graph is a DAG, no upstream package can name any declaration belonging to this package (that would create a cycle), and no sibling package can independently define a declaration with this package's identity. Therefore, no term in `[structural_end .. total_terms)` can ever be structurally equal to any term in any upstream or sibling `.flimg` image!
   - The loader mounts this entire partition directly as a read-only `mmap` slice, assigns it a contiguous virtual interval `[term_base, term_end)` in the `2³¹..2³²-2` mount space (`live_raw = term_base + (disk - 64)`), and performs **zero byte copies, zero deserialization, and zero mutations to mapped pages**.

Resolving any child `DiskTermId` stored inside an `mmap`-mounted image compiles down to a four-branch inline function with no heap access and no locks:

```rust
#[inline(always)]
pub fn resolve_disk_term(&self, img: &MountedImage, raw: DiskTermId) -> TermId {
    let bits = raw.0;
    if bits < PREINTERNED_COUNT {
        return TermId(bits);
    }
    if (bits & 0x8000_0000) != 0 {
        return img.term_imports[(bits & 0x7FFF_FFFF) as usize];
    }
    if bits < img.structural_end {
        return img.structural_remap[(bits - PREINTERNED_COUNT) as usize];
    }
    TermId(img.term_base + (bits - PREINTERNED_COUNT))
}
```

#### Read-Only `MountedImage` Descriptor Contract

Each mounted `.flimg` dependency exposes a compact immutable descriptor populated once during workspace initialization:

```rust
/// Read-only runtime view over a single `PROT_READ`-mapped upstream `.flimg` v5 artifact.
pub struct MountedImage {
    /// Contiguous virtual range `[term_base, term_end)` in `0x8000_0000..0xFFFF_FFFF`.
    pub term_base: u32,
    pub term_end: u32,
    /// Disjoint monotonic declaration range `[decl_base, decl_end)` assigned to this package.
    pub decl_base: u32,
    pub decl_end: u32,
    /// Upper bound of the purely structural prefix `[64..structural_end)`.
    pub structural_end: u32,
    /// Live `TermId`s resolved for `ImportTable` entries (`bit31 == 1`).
    pub term_imports: Box<[TermId]>,
    /// Live canonical `TermId`s for the small structural prefix `[64..structural_end)`.
    pub structural_remap: Box<[TermId]>,
    /// Zero-copy slices pointing directly into the read-only `mmap` backing buffer:
    /// `tags: &[RawTag]`, `data: &[u32]`, `hashes: &[u64]`, `extra: &[u32]`, and static SwissTable.
    pub mmap_view: FlimgTermView,
}
```

#### On-Demand Resolution Against Mounted Upstream Images

Suppose a worker thread compiling `app` dynamically calls `pool.intern_term(tid, key)` where `key` constructs a type anchored in an upstream package `P` (for instance, `Vec<JsonValue, DefaultAllocator, DefaultAllocator.default>`, anchored in `json_kit`), and the dynamic `Shard` table misses:

1. **Owner-image localization**: Inspect the referenced `DeclId`s and child `TermId`s in `key`. Identify the highest package rank (via binary search over the monotonic `[decl_base, decl_end)` ranges and O(1) 64K directory lookup for mounted child `TermId`s). If the maximum rank belongs to a mounted image `owner_img` (not the current local package), then any pre-existing canonical instance of `key` can reside **only** in `owner_img` (never in any other mounted image).
2. **Static `mmap` SwissTable probe**: Using the deterministic `full_hash = stable_hash64(key)`, probe `owner_img`'s read-only SIMD SwissTable directly in mapped memory via control-byte matching (`h2 = (full_hash & 0x7F) as u8`).
3. **Hit vs. miss**:
   - **Hit**: Return `TermId(owner_img.term_base + (idx - 64))` directly—without ever warming `owner_img`'s tens of thousands of entries into the in-memory dynamic `Shard` tables! Optionally cache hot hits in the shard if profiling warrants, while preserving the exact same canonical `TermId`.
   - **Miss**: Proceed to the normal sharded local write path (§3.3 step 5) to allocate a new local `TermId` in the current package's writable slab.

#### End-to-End Safety and Correctness Properties

This protocol achieves three simultaneous guarantees:

1. **Zero-decode cold startup & OS demand paging**: Only pages actually touched by active queries in the current compilation are faulted in by the OS kernel.
2. **Global canonical uniqueness**: For every pair of live handles `a, b: TermId` anywhere in the compiler—whether pre-interned, dynamically interned on any thread, or mapped from any `.flimg` image—structural equality is strictly equivalent to integer equality (`a == b` in 1 CPU cycle).
3. **Immunity to `SIGBUS` UB**: Mounted `.flimg` files are mapped read-only (`PROT_READ`), named by content address (`<hash>.flimg`), and published exclusively via atomic `rename(2)`—never overwritten or truncated in place while any reader holds a mapping.

---

## 3. Sharded Concurrent SoA Storage Architecture (`PoolLocal` + `Shard`)

### 3.1 Overall Memory Structure

Inspired by the per-thread write-buffer + power-of-two sharded concurrent hash-table design of Zig's `InternPool.zig`, `SemanticPool` adapts the architecture to Rust's aliasing and memory-safety model using **fixed-size append-only chunks** instead of doubling arena reallocations. Fixed-size chunks completely eliminate the `2x–3x` wasted dead capacity caused by geometric buffer growth, keep every published pointer stable for the lifetime of the pool without relocation, and remove global `malloc` lock contention from the hot path:

```rust
/// Process-level concurrent semantic interning pool owned by `Fcu`.
/// All read-only queries through `&SemanticPool` are 100% lock-free.
pub struct SemanticPool {
    /// Per-thread private write buffers indexed by thread ID (up to 128 slots, lazily initialized).
    /// Writes strictly belong to single owner thread `tid`; reads are 100% lock-free across all threads.
    locals: Box<[PoolLocal]>,

    /// Power-of-two sharded tables (default 64 shards: <2% write contention across 16-32 cores).
    term_shards: Box<[Shard<TermId>]>,
    sym_shards: Box<[Shard<SymId>]>,
    env_shards: Box<[Shard<RuntimeEnvId>]>,
    /// Cross-thread shared memoization table for pure comptime calls
    /// (interfaces with `03-body-ir-and-comptime.md`).
    memo_shards: Box<[MemoShard]>,

    /// Read-only zero-copy mounted upstream `.flimg` image table (immutable after startup mounting).
    mounted_images: Box<[MountedImage]>,

    /// Registry of canonical global runtime singletons (e.g., `DefaultAllocator.default`, `static` items).
    global_runtimes: GlobalRuntimeRegistry,
}
```

#### Concurrency & Sharding Rationale

- **Read-mostly workload profile**: During parallel elaboration of `complex/flurry`, >90% of `intern_*` calls hit already-interned terms, and 100% of type inspections (`tag`, `data`, `extra_slice`, `sort`, `stable_hash`, `sym_str`, `runtime_env`) are pure reads. Making the entire read surface lock-free (`&SemanticPool`) guarantees linear multi-core read scaling with zero atomic writes on read hits.
- **64-shard write dispersion**: On a 16-core or 32-core machine, distributing write misses across 64 independent shards by `full_hash & 63` keeps per-shard lock collision probability below **2%** even during cold-start bursts, while keeping per-shard metadata compact.
- **Immutability of `mounted_images`**: All upstream `.flimg` dependencies are mounted before parallel `UnitElab` workers begin, allowing `mounted_images` to be stored as a plain immutable `Box<[MountedImage]>` requiring zero synchronization during compilation.

### 3.2 Per-Thread Append-Only Chunked SoA (`PoolLocal`)

Each `PoolLocal` is aligned to a 64-byte cache line (`#[repr(C, align(64))]`) and segregates its cross-thread read directory from its thread-private write cursor onto distinct cache lines, eliminating false sharing between workers reading previously published terms and the owner thread appending new terms:

```rust
pub const TERM_CHUNK_SHIFT: u32 = 12;
pub const TERM_CHUNK_LEN: usize = 1 << TERM_CHUNK_SHIFT;   // 4,096 terms / chunk
pub const MAX_TERM_CHUNKS: usize = 1 << (24 - TERM_CHUNK_SHIFT); // 4,096 chunks = 16.7M terms

pub const EXTRA_CHUNK_SHIFT: u32 = 14;
pub const EXTRA_CHUNK_LEN: usize = 1 << EXTRA_CHUNK_SHIFT; // 16,384 u32s = 64 KiB / chunk
pub const MAX_EXTRA_CHUNKS: usize = 1 << (24 - EXTRA_CHUNK_SHIFT); // 1,024 chunks

pub const STR_CHUNK_SHIFT: u32 = 16;
pub const STR_CHUNK_LEN: usize = 1 << STR_CHUNK_SHIFT;     // 65,536 bytes = 64 KiB / chunk

/// Single Term chunk: strictly hot/cold separated SoA layout (52 KiB total).
#[repr(C, align(64))]
pub struct TermChunk {
    /// Hot column 1: 1-byte tags (4 KiB; 64 tags fit in a single 64-byte cache line).
    pub tags: [UnsafeCell<RawTag>; TERM_CHUNK_LEN],
    /// Hot column 2: 4-byte inline payload or thread-local extra offset (16 KiB; 16 payloads/cache line).
    pub data: [UnsafeCell<u32>; TERM_CHUNK_LEN],
    /// Cold column: 8-byte deterministic 64-bit structural hash (32 KiB, separate pages/cache lines;
    /// touched only during interning and fingerprint queries).
    pub hashes: [UnsafeCell<u64>; TERM_CHUNK_LEN],
}

/// Single Extra chunk: contiguous `[u32]` variable-length payload page (64 KiB).
#[repr(C, align(64))]
pub struct ExtraChunk {
    pub words: [UnsafeCell<u32>; EXTRA_CHUNK_LEN],
}

/// Per-thread private storage: reader directory and writer cursor reside on separate cache lines.
#[repr(C, align(64))]
pub struct PoolLocal {
    // --- Cross-thread read-only region (chunk pointers loaded via Acquire; never freed until SemanticPool::drop) ---
    term_chunks: Box<[AtomicPtr<TermChunk>; MAX_TERM_CHUNKS]>,
    extra_chunks: Box<[AtomicPtr<ExtraChunk>; MAX_EXTRA_CHUNKS]>,
    /// Dedicated table for oversized immutable payloads exceeding 64 KiB (> 16,384 u32s;
    /// rare large constant arrays or long strings).
    large_extras: ChunkedImmutableVec<Box<[u32]>>,
    /// `SymId` metadata chunks (each `SymId` stores `byte_start` + `byte_len`) and 64 KiB UTF-8 byte chunks.
    sym_meta_chunks: Box<[AtomicPtr<SymMetaChunk>; MAX_TERM_CHUNKS]>,
    sym_byte_chunks: Box<[AtomicPtr<ByteChunk>; MAX_EXTRA_CHUNKS]>,
    large_strings: ChunkedImmutableVec<Box<str>>,
    /// `RuntimeEnvId` chunks (each entry stores `extra_offset: u32` + `len: u16` + `flags: u16` + cold `hash: u64`).
    env_chunks: Box<[AtomicPtr<EnvChunk>; MAX_TERM_CHUNKS]>,

    // --- Single-thread exclusive write cursor region (isolated 64B cache line, owner tid only, zero atomics) ---
    write: CachePadded<UnsafeCell<PoolLocalCursor>>,
}

struct PoolLocalCursor {
    term_len: u32,
    extra_len: u32,
    sym_len: u32,
    sym_byte_len: u32,
    env_len: u32,
}
```

#### Cache-Hierarchy Analysis of `TermChunk` (Hot/Cold SoA Split)

In an Array-of-Structures (AoS) layout `{ tag: u8, _pad: [u8; 3], data: u32, hash: u64 }` (16 bytes/entry), every type inspection (`pool.tag(id)`, `pool.sort(id)`, `pool.nominal_decl(id)`) drags 8 bytes of cold structural hash and 3 bytes of padding into L1d—wasting **68.75% of cache-line bandwidth** on bytes that type-checking and layout computation never touch.

By splitting `TermChunk` into three contiguous SoA arrays (`tags`: 4 KiB, `data`: 16 KiB, `hashes`: 32 KiB):

- **64 tags** share a single 64-byte L1 cache line (`tags` occupies exactly one 4 KiB OS page per 4,096 terms).
- **16 payloads** share a single 64-byte L1 cache line (`data` occupies four 4 KiB pages).
- **Cold `hashes`** sit on completely disjoint 4 KiB pages (eight pages per chunk), touched exclusively during `intern_term`, hash-table rehashes, and fingerprint emission.

#### Mapping `PoolLocal` Chunks onto the `1+31` Virtual Address Space

Under the `1+31` virtual address space (§2.2), the same append-only chunked SoA mechanics scale seamlessly from per-lane `TERM_CHUNK_SHIFT = 12` to global chunk claiming at `CHUNK_SHIFT = 14` (16,384 terms/chunk, 131,072 chunks total in a 2-level `128 × 1,024` directory):

- Each `PoolLocal` maintains an active local chunk pointer and bump cursor (`in_chunk_len: u32`).
- Appending a term requires **zero global atomics** until the active chunk fills; only once every 16,384 terms does `PoolLocal` issue a single `fetch_add(1, Ordering::Relaxed)` on the global `next_chunk: AtomicU32` counter to claim the next exclusive chunk ID, allocate its `TermChunk` + paired `ExtraChunk` storage, and publish the chunk pointer into the 2-level lock-free directory with `Ordering::Release`.
- Because `PoolLocal` exclusively owns every chunk it claims while writing, write cursors remain strictly thread-local with zero atomic overhead, while every published `TermId` lives in the unified `64..2^31` address space with no thread-ID bit field and no per-thread 16.77M ceiling.

#### Contiguous Slice Guarantee and Zero-UAF Proof (Rust Memory Model / Miri-Sound)

`SemanticPool` relies on interior mutability (`UnsafeCell` + `AtomicPtr` + `AtomicU32`) to avoid reader-writer locks. Soundness under Rust's memory model (including Stacked Borrows / Tree Borrows and Miri verification) is established by two strict invariants:

1. **Contiguous Slice Invariant**:
   - When writing a variable-length payload of length `len <= EXTRA_CHUNK_LEN`: if the active `ExtraChunk` has fewer than `len` remaining `u32` words, the writer advances `extra_len` directly to the start of the next chunk `(chunk_idx + 1) << EXTRA_CHUNK_SHIFT` (amortized slack waste **`< 0.1%`**). Consequently, `pool.extra_slice(slice) -> &[u32]` **always** returns a single contiguous Rust slice within one `ExtraChunk`, with no boundary-straddling copies.
   - When `len > EXTRA_CHUNK_LEN` (> 64 KiB, e.g., huge comptime byte arrays or mega-tuples), the payload is allocated in `large_extras: ChunkedImmutableVec<Box<[u32]>>`, and `ExtraSlice.start` / length dispatch routes directly to that immutable `Box<[u32]>`.
   - `SymId` strings obey the identical chunk-alignment and `large_strings: ChunkedImmutableVec<Box<str>>` fallback rule, guaranteeing that `pool.sym_str(sym) -> &str` returns a zero-copy immutable `&str` for every string of any length.

2. **Formal Happens-Before Synchronization Chain**:

```text
Writer Thread (exclusive owner of PoolLocal[tid])          Reader Thread (any thread with &SemanticPool)
=================================================          =============================================
1. Allocate & zero-init new TermChunk / ExtraChunk
2. chunk_slot.store(ptr, Release) ───────────┐
3. Write tags[i], data[i], hashes[i], extra  │ (transitively ordered before step 4)
4. Write *entry.hash_hi.get() = hash_hi      │
5. entry.value.store(id, Release) ───────────┼─────────────▶ 6. raw = entry.value.load(Acquire)
   (or shard.table.store(new_ptr, Release))  │               7. Read *entry.hash_hi.get()  [safe: HB 4→5→6]
                                             └─────────────▶ 8. ptr = chunk_slot.load(Acquire)
                                                             9. Read tags[i], data[i], extra [safe: HB 3→5→6 & 2→8]
```

- **Single-writer exclusivity**: Only owner thread `tid` ever writes to `PoolLocal[tid]`'s active cursor and unwritten slots, statically enforced by `PerThread<'fcu>` owning `&mut` access to its assigned `tid`.
- **Write-once immutability**: Once slot `i` has been populated and published via step 5 (`Release`), its bytes in `tags`, `data`, `hashes`, `extra`, `sym_meta`, `sym_bytes`, and `env` are **never mutated, never reallocated, and never moved** for the entire lifetime of `SemanticPool`.
- **Deferred deallocation**: All chunks and retired hash tables are freed **exclusively** when `SemanticPool` is dropped (`&mut self`) or at an explicit quiescent GC safepoint where no reader references exist.
- **Conclusion**: Zero data races, zero dangling pointers, zero reader-writer locks, and zero global `malloc` contention—provably sound under Miri.

### 3.3 Sharded Open-Addressing Table (`Shard<Id>`) Concurrency Protocol

Each shard pairs a lock-free readable open-addressing table pointer with a mutex-protected writer state on an isolated cache line:

```rust
#[repr(C)]
pub struct ShardEntry {
    /// High 32 bits of the 64-bit deterministic structural hash
    /// (written strictly before `value`'s Release store; read strictly after `value`'s Acquire load).
    pub hash_hi: UnsafeCell<u32>,
    /// Atomically stored interned ID; `u32::MAX` denotes an empty slot.
    pub value: AtomicU32,
}

#[repr(C)]
pub struct ShardTable {
    pub mask: u32, // capacity - 1 (capacity is always a power of two, initial = 256)
    pub capacity: u32,
    pub entries: [ShardEntry], // Dynamically Sized Type (DST), single aligned heap allocation
}

#[repr(C, align(64))]
pub struct Shard<Id> {
    /// Read path touches ONLY this cache line: single Acquire pointer load, 100% lock-free.
    table: CachePadded<AtomicPtr<ShardTable>>,
    /// Write-path shard mutex (contended only on insert misses; uniformly spread across 64 shards by `hash & 63`).
    mutate: CachePadded<parking_lot::Mutex<ShardWriteState>>,
    _marker: PhantomData<Id>,
}

struct ShardWriteState {
    len: u32,
    /// Retired tables from previous 2x resizes, kept alive until `SemanticPool::drop` or quiescent
    /// safepoint to prevent reader UAF. Geometric series sum is strictly < 1.0x current live table size
    /// (<= 4 MiB total across the whole program).
    retired: Vec<*mut ShardTable>,
}
```

#### Complete 5-Step Execution Flow of `SemanticPool::intern_term(tid: ThreadId, key: &TermKey) -> TermId`

1. **Pre-interned O(1) fast path**:
   - Match the 30 primitives, 5 `DomainMarker`s, common `PrimitiveBitVec` widths (`1, 8, 16, 32, 64`), `ValUnit`, `ValBool`, `ValIntI32(0/1/-1)`, `ValString(SymId::EMPTY)`, `ValTuple([])`, `ClosureContextValue([])`, `Tuple([])`, `Pointer(U8/Void)`, and `Optional(Usize/Bool/U8)` directly to their fixed constants `TermId(0..64)`.
   - Cost: **0 hashes, 0 shard lookups, 0 memory reads**.
2. **O(arity) deterministic hashing**:
   - Compute `full_hash: u64` using fixed-seed `xxh3_64` over `(RawTag, immediate fields, pool.stable_hash(child_i)...)`. Because every child `TermId` already caches its 64-bit structural hash in its cold column, hashing any composite term is strictly **O(arity)**—never recursive!
   - Extract `shard_idx = (full_hash as usize) & (num_shards - 1)` and `hash_hi = (full_hash >> 32) as u32`.
3. **Lock-free read probe (hot path, >90% hit rate)**:
   - Load `table = shard.table.load(Ordering::Acquire)`.
   - Linearly probe starting at `slot = (hash_hi as usize) & (table.mask as usize)`:
     - Load `raw = entry.value.load(Ordering::Acquire)`.
     - If `raw == u32::MAX`: slot is empty; break out of probe (cache miss).
     - If `*entry.hash_hi.get() != hash_hi`: advance to `(slot + 1) & mask`. This 32-bit tag filter rejects **99.99999998%** (`1 - 2^-32`) of hash collisions without touching `TermChunk` or `ExtraChunk`!
     - If `self.term_matches_key(TermId(raw), key)`: **immediately return `TermId(raw)`**.
4. **On-demand `mmap` static SwissTable probe**:
   - If `key` belongs to a mounted upstream `.flimg` image `img` (determined in O(1)/O(log M) by the maximum package rank of referenced declarations/children; see §2.4), probe `img.term_swiss_table` with `full_hash`.
   - On hit, return the canonical `mmap` `TermId` directly without allocating local storage.
5. **Sharded write slow path**:
   - Acquire `let mut guard = shard.mutate.lock();`.
   - **Double-checked re-probe**: Reload `table = shard.table.load(Ordering::Relaxed)` (synchronized by the mutex) and re-probe to detect whether another thread inserted the exact same `key` between step 3 and acquiring the lock. If found, unlock and return the winner's `TermId` immediately—guaranteeing zero duplicate interned terms.
   - **Append to thread-private storage**: Write variable-length words to `PoolLocal[tid]`'s `extra` buffer and `(tag, data, full_hash)` to `PoolLocal[tid]`'s `TermChunk`, obtaining `new_id: TermId`.
   - **Load-factor check & lock-free resize**:
     - If `(guard.len + 1) * 8 > table.capacity * 5` (load factor `> 62.5%`):
       1. Allocate a new `ShardTable` at `2 * table.capacity` (all `value` slots initialized to `u32::MAX`).
       2. Rehash every occupied entry from the old table into the new table, plus insert `(hash_hi, new_id)`.
       3. Push the old table pointer onto `guard.retired`.
       4. Publish `shard.table.store(new_ptr, Ordering::Release)`.
     - Otherwise (in-place insertion into the empty slot found during re-probe):
       1. Write `*entry.hash_hi.get() = hash_hi`.
       2. Publish `entry.value.store(new_id.0, Ordering::Release)`.
   - Increment `guard.len += 1`, release `shard.mutate`, and return `new_id`.

#### Concurrent Resize Safety Analysis

Consider Reader R loading `old_table` via `Acquire` immediately before Writer W doubles the shard table and stores `new_table` via `Release`:

- `old_table` is never mutated after W begins cloning it into `new_table`, and `old_table` remains live inside `guard.retired` until `SemanticPool::drop`.
- Therefore, R continues probing `old_table` safely with zero risk of UAF or torn reads.
- If R misses an entry that W concurrently inserted only into `new_table`, R falls through to step 5, acquires `shard.mutate`, reloads `new_table`, and immediately hits W's entry during the double-checked re-probe—never creating a duplicate `TermId`.

#### Deterministic `stable_hash64` Composition and Multi-Threaded Edge-Case Matrix

Why must `SemanticPool` hash every child by `pool.stable_hash(child_i)` rather than by raw integer `child_i.0`? Because raw `TermId` numbers depend on worker scheduling order and image mount offsets (`term_base`), whereas `stable_hash64` is a pure structural Merkle hash over `(RawTag, canonical immediate fields, child stable_hashes..., canonical DeclId/SymId content)`. This structural invariance guarantees that a dynamically constructed `TermKey` on worker thread 7 produces the **exact same 64-bit hash** stored inside an upstream `.flimg` image's prebuilt read-only SIMD SwissTable—enabling zero-warming cross-image O(1) probes!

| Concurrent Edge Case | Synchronizing Mechanism | Safety & Uniqueness Outcome |
|---|---|---|
| Two workers concurrently intern the exact same unseen `TermKey` | Both map to the same `shard_idx = full_hash & 63` and serialize on `shard.mutate.lock()` | Winner allocates in its `PoolLocal` and publishes via `Release`; loser finds winner's `TermId` on double-checked re-probe and returns it without allocating |
| Reader probes shard while writer executes 2× rehash | `shard.table.load(Acquire)` vs. `shard.table.store(new_ptr, Release)`; old table pushed to `guard.retired` | Reader finishes probing immutable `old_table` with zero UAF; on miss, re-probes `new_table` under `mutate` lock |
| Worker exhausts active 16K term chunk (`in_chunk_len == 16,384`) | Single `next_chunk.fetch_add(1, Relaxed)` + zero-init + 2-level directory `Release` store | Other threads never observe the new chunk until a `TermId` referencing it is published through a `Shard` `Release` store |
| Oversized payload (`len > EXTRA_CHUNK_LEN`, > 64 KiB) | Routed to append-only `large_extras: ChunkedImmutableVec<Box<[u32]>>` (same for `large_strings`) | `pool.extra_slice(slice)` / `pool.sym_str(sym)` still return single contiguous slices without chunk splitting |
| Unbounded hash collision (`hash_hi` matches distinct key) | Full structural comparison `self.term_matches_key(TermId(raw), key)` after `hash_hi` filter | Exact equality verified before returning `TermId(raw)`; linear probing advances to next slot on rare 32-bit `hash_hi` collision |

### 3.4 Deterministic S-Expression `Display` Adapters (Compliant with `AGENTS.md` §5)

Handles alone carry opaque integer indices that depend on thread scheduling order. To guarantee byte-for-byte deterministic diagnostics, IR dumps, and golden test snapshots regardless of worker count or scheduling order, all public formatting goes through pool-contextual S-expression adapters that **never print `tid`/`lane`, raw `TermId` numbers, hash values, or memory addresses**:

```rust
pub struct TermDisplay<'a>(pub &'a SemanticPool, pub TermId);
pub struct TypeRefDisplay<'a>(pub &'a SemanticPool, pub TypeRef);
pub struct RuntimeEnvDisplay<'a>(pub &'a SemanticPool, pub RuntimeEnvId);
```

Example formatted output (canonical Lisp-style S-expression):

```lisp
(type-ref
  (core (nominal (head (decl 412)) (arguments (primitive u8) (nominal (head (decl 88)) (arguments ())) (hole (index 0) (sort runtime)))))
  (env (slot 0 (local (owner 19) (binding 3)))))
```

#### Canonical S-Expression Grammar Contract

| Adapter / Construct | Canonical S-Expression Form | Forbidden Fields |
|---|---|---|
| `TypeRefDisplay` (closed, `env == EMPTY`) | `(type-ref (core <term>) (env ()))` | Raw `TermId` / `RuntimeEnvId` integers |
| `TypeRefDisplay` (with holes) | `(type-ref (core <term>) (env (slot 0 <atom>) ...))` | Thread IDs, chunk indices, pointers |
| `RuntimeAtom::Global` | `(global <canonical-path-or-id>)` | Process-local addresses |
| `RuntimeAtom::Rigid` / `Bound` | `(rigid (decl <id>))` / `(bound (depth <d>) (index <i>))` | Transient `MetaId` |
| `RuntimeAtom::Local` / `Field` | `(local (owner <unit>) (binding <slot>))` / `(field (base <idx>) (index <f>))` | Unnormalized caller `RuntimeId` |
| `TermDisplay` (`Nominal` / `NormalForm*`) | `(nominal (head (decl <id>)) (arguments ...))` / `(normal-form (sort <s>) (head (decl <id>)) (arguments ...))` | `stable_hash64` or shard slot numbers |

Every `DeclId` emitted in canonical dumps is deterministically assigned by the package/module topological order defined in [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md), ensuring that single-threaded and 32-threaded compilations produce identical S-expressions byte for byte.

---

## 4. Complete SoA Encoding Table for All 62 `nir::Term` Variants

> **Strict Compliance with [`AGENTS.md` §5](../../../AGENTS.md) Semantic Prohibitions**:
> 1. **Zero Special-Casing Principle**: `Tuple` and `meta.List<Type>` **must never** receive dedicated `RawTag`s, special NF parameter slots, or special expansion rules! `Tuple<...Es: meta.List<Type>>` is encoded identically to every user-defined normal-form type as `RawTag::NormalFormType { head: TupleDeclId, args: [ValNominal { ty: NormalFormType(ListDeclId, [TYPE]), variant: NONE, fields: [...] }] }`, and normal-form heads never expand.
> 2. **Ban on Call-Site `RuntimeId` in the Pool**: Legacy `Term::Runtime(RuntimeId)` is split into canonical global singletons (`RawTag::RuntimeGlobal(GlobalRuntimeId)`) and abstract template holes (`RawTag::Hole(index, Runtime)`), while concrete local bindings live exclusively in `TypeRef.env: RuntimeEnvId`.
> 3. **Safe Zero-Copy Encoding**: `RawTag(u8)` uses values `0..=71` (72 tag codes, with 184 values reserved; note that legacy tags `10` and `29` are intentionally unassigned/reserved so tag numbers remain ABI-stable). Every `extra` field is unpadded little-endian `u32`.

### 4.1 Complete Mapping Table (Covering All 62 Variants in `compiler/nir/src/types.rs:492-717`)

| # | Legacy `nir::Term` Variant | `RawTag(u8)` Code | `data: u32` Meaning | `extra: [u32]` Layout (`0` = zero extra payload) | Notes / Canonicalization Invariants |
|---:|---|---|---|---|---|
| 1a | `Primitive(Type..F64)` (30 kinds) | `0` `Primitive` | `prim_id: u32 (0..29)` | `0` | All pre-interned at `TermId(0..30)` |
| 1b | `Primitive(BitVec(w))` | `1` `PrimitiveBitVec` | `width: u32` | `0` | `w ∈ {1,8,16,32,64}` pre-interned at `35..39` |
| 17-21 | `ClosureContextType` / `EffectRowType` / `ErrorRowType` / `ReachabilityType` / `AnyType` | `2` `DomainMarker` | `kind: u32 (0..4)` | `0` | Pre-interned at `TermId(30..35)` |
| 33 | `Optional(Box<Term>)` | `3` `Optional` | `inner: TermId` | `0` | Single-layer observable; never flattened (`??T != ?T`) |
| 34 | `Pointer(Box<Term>)` | `4` `Pointer` | `inner: TermId` | `0` | `Pointer(U8/Void)` pre-interned at `50..51` |
| 35 | `Lift(Box<Term>)` | `5` `Lift` | `inner: TermId` | `0` | Runtime-dependent domain wrapper (`lift T`) |
| 36 | `ComptimeFunction(Box<Term>)` | `6` `ComptimeFunction` | `inner: TermId` | `0` | `inner` must be `Function` |
| 38 | `UnsafeFunction(Box<Term>)` | `7` `UnsafeFunction` | `inner: TermId` | `0` | Must not nest with `PureFunction` |
| 39 | `PureFunction(Box<Term>)` | `8` `PureFunction` | `inner: TermId` | `0` | Must not nest with `UnsafeFunction` |
| 37 | `NormalFormFunction(inner)` | `9` `NfFn` | `inner: TermId` | `0` | Collector parameters described by inner `Function` signature; legacy tag `10` reserved/unused |
| 14a | `Nominal { decl, args: [] }` | `11` `NominalNullary` | `decl: DeclId` | `0` | **High-frequency zero-extra fast path** (`Layout`, `AllocErr`, `SystemAllocator`, etc.) |
| 14b | `Nominal { decl, args }` (`len>0`) | `12` `Nominal` | `extra_idx` | `[decl: DeclId, len: u32, args: TermId[len]]` | General struct / enum / newtype instantiation |
| 15a | `TraitObject { iface, args: [] }` | `13` `TraitObjNullary` | `interface: DeclId` | `0` | Zero-argument `dyn Trait` fast path |
| 15b | `TraitObject { iface, args }` | `14` `TraitObj` | `extra_idx` | `[interface: DeclId, len: u32, args: TermId[len]]` | Never expanded; fixed 2-word representation |
| 16a | `NormalForm { head, Type, args }` | `15` `NormalFormType` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | **Universal NF head (covers `Tuple`, `List`, `Array`, and all user NFs)** |
| 16b | `NormalForm { head, ComptimeValue, args }` | `16` `NormalFormValue` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | Head never expands |
| 16c | `NormalForm { head, Runtime, args }` | `17` `NormalFormRuntime` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | Head never expands |
| 40 | `Function { parameters, result }` | `18` `Function` | `extra_idx` | `[result: TermId, param_len: u32, param_tys: TermId[param_len], packed_sorts: u32[ceil(param_len/16)], (abi: SymId, (collector_bits: u32[]?, flags: u32)?)?]` | 2-bit `Sort` per parameter; introduces 1 de Bruijn binder frame (FLIM v8 tail below) |
| 2 | `ErrorResult { errors, result }` | `19` `ErrorResult` | `extra_idx` | `[result: TermId, err_len: u32, errors: TermId[err_len]]` | Flattens nesting, deduplicates, and canonically sorts on construction; empty row collapses to `result` |
| 3 | `DeferredErrorResult { errors, result }` | `20` `DeferredErrorResult` | `extra_idx` | `[errors_list: TermId, result: TermId]` | Known error layers hoisted into enclosing `ErrorResult` |
| 7 | `Computation { effects, result }` | `21` `Computation` | `extra_idx` | `[result: TermId, op_count: u32, (op_decl: DeclId, arg_len: u32, args: TermId[arg_len])*]` | Preserves handler layer ordering; never deduplicates without proof |
| 23 | `ContextualClosure { context, sig }` | `22` `ContextualClosure` | `extra_idx` | `[context: TermId, signature: TermId]` | Empty context reduces to `signature` |
| 24 | `Closure { environment, signature }` | `23` `Closure` | `extra_idx` | `[signature: TermId, env_len: u32, env: TermId[env_len]]` | Preserves capture type ordering |
| 22 | `ClosureContextValue(Vec<Term>)` | `24` `ClosureContextValue` | `extra_idx` | `[len: u32, tys: TermId[len]]` | `len == 0` pre-interned at `TermId(48)` |
| 25 | `Tuple(Vec<Term>)` | `25` `Tuple` | `extra_idx` | `[len: u32, items: TermId[len]]` | Internal product view / legacy frontend only; never replaces `NormalFormType(Tuple)` |
| 26 | `Record(Vec<(String, Term)>)` | `26` `Record` | `extra_idx` | `[len: u32, (name: SymId, ty: TermId)[len]]` | Preserves declared field order |
| 4 | `FieldType { subject, field }` | `27` `FieldType` | `extra_idx` | `[subject: TermId, field: TermId]` | Reduces immediately on closed `Record` + `ValSymbol` |
| 5 | `VariantFieldType { subj, var, fld }` | `28` `VariantFieldType` | `extra_idx` | `[subject: TermId, variant: TermId, field: TermId]` | Symbolic enum variant field projection |
| 8 | `AssociatedType { origin, args, subj }` | `30` `AssociatedType` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, args: TermId[arg_len]]` | Records trait query identity, never the selected `impl` |
| 9 | `AssociatedValue(Box<...>)` | `31` `AssociatedValue` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, args: TermId[arg_len]]` | `Sort::ComptimeValue` |
| 10 | `AssociatedTypeCall(Box<...>)` | `32` `AssociatedTypeCall` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, call_arg_len: u32, args: TermId[..], call_args: TermId[..]]` | Application of a type-returning associated callable |
| 11 | `ComptimeCall(Box<...>)` | `33` `ComptimeCall` | `extra_idx` | `[decl: DeclId, ty: TermId, ty_arg_len: u32, arg_len: u32, ty_args: TermId[..], args: TermId[..]]` | `sort = Sort::of_comptime_domain(ty)` |
| 12 | `CodeExpr(Box<CodeExprType>)` | `34` `CodeExpr` | `extra_idx` | `[result: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< x: T \|- R >` |
| 13 | `CodePattern(Box<CodePatternType>)` | `35` `CodePattern` | `extra_idx` | `[subject: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< T \|- x: U >` |
| 41 | `Hole { index, sort }` | `36` `Hole` | `(sort << 16) \| (index as u16)` | `0` | **Zero extra**! Explicit core slot interpreted via `TypeRef.env` |
| 42a | `Bound { depth, index, sort }` | `37` `Bound` | `(sort << 30) \| ((depth as u16) << 14) \| (index & 0x3FFF)` | `0` | **Zero extra**! Covers `depth <= 65535`, `index <= 16383` |
| 42b | `Bound` (oversized depth/index fallback) | `38` `BoundLarge` | `extra_idx` | `[depth: u32, index: u32, sort: u32]` | Fallback for extreme machine-generated signatures |
| 43a | `Rigid { decl, Sort::Type }` | `39` `RigidType` | `decl: DeclId` | `0` | **Zero extra**! Definition-site rigid type parameter |
| 43b | `Rigid { decl, Sort::ComptimeValue }` | `40` `RigidValue` | `decl: DeclId` | `0` | **Zero extra**! Definition-site rigid value parameter |
| 43c | `Rigid { decl, Sort::Runtime }` | `41` `RigidRuntime` | `decl: DeclId` | `0` | **Zero extra**! Definition-site rigid `quote` runtime-dependent parameter |
| 44 | `Runtime(RuntimeId)` (global singleton) | `42` `RuntimeGlobal` | `origin: GlobalRuntimeId` | `0` | **Canonical global singletons only**; call-site local `RuntimeId` banned from pool |
| 45 | `RuntimeField { base, index }` | `43` `RuntimeField` | `extra_idx` | `[base: TermId, field_index: u32]` | `base` must have `Sort::Runtime` (`Hole`/`Bound`/`RigidRuntime`/`RuntimeGlobal`/`RuntimeField`) |
| — | `TypeCore { holes, body }` | `44` `TypeCore` | `extra_idx` | `[body: TermId, hole_len: u32, hole_tys: TermId[hole_len], packed_sorts: u32[ceil(hole_len/16)]]` | Complete dependent-hole telescope signature wrapper |
| 46 | `Unit` | `45` `ValUnit` | `0` | `0` | Pre-interned at `TermId(40)` |
| 47 | `Bool(bool)` | `46` `ValBool` | `0 \| 1` | `0` | Pre-interned at `TermId(41/42)` |
| 48 | `Char(char)` | `47` `ValChar` | `ch as u32` | `0` | Zero extra (Unicode scalar value) |
| 50 | `Float16(u16)` | `48` `ValFloat16` | `bits as u32` | `0` | Preserves exact IEEE 754 bit pattern |
| 51 | `BFloat16(u16)` | `49` `ValBFloat16` | `bits as u32` | `0` | Preserves exact BFloat16 bit pattern |
| 52 | `Float32(u32)` | `50` `ValFloat32` | `bits: u32` | `0` | Preserves exact IEEE 754 bit pattern |
| 53 | `Float64(u64)` | `51` `ValFloat64` | `extra_idx` | `[lo: u32, hi: u32]` | Preserves exact IEEE 754 bit pattern |
| 60a | `Integer` (fits in `i32`) | `52` `ValIntI32` | `val as i32 as u32` | `0` | **Zero-extra fast path** (covers 99% of constant integers); `0/1/-1` pre-interned |
| 60b | `Integer` (arbitrary precision) | `53` `ValIntBig` | `extra_idx` | `[sign_len: u32 (bit31=neg, low31=limb_len), limbs: u32[limb_len]]` | Little-endian base 2^32, no trailing zero limbs, zero is always positive (and routed to `ValIntI32(0)`) |
| 61 | `Float(DecimalValue)` | `54` `ValDecimal` | `extra_idx` | `[digits: SymId, flags_exp_len: u32 (b31=neg_val, b30=neg_exp, low30=exp_limbs), exp_limbs: u32[..]]` | Preserves `-0.0` sign bit and exact decimal exponent |
| 49 | `BitVec(BitVec)` | `55` `ValBitVec` | `extra_idx` | `[width: u32, words: u32[ceil(width/32)]]` | High padding bits strictly zeroed |
| 54 | `String(Arc<str>)` | `56` `ValString` | `sym: SymId` | `0` | Zero extra; UTF-8 deduplicated by value |
| 55 | `Symbol(Arc<str>)` | `57` `ValSymbol` | `sym: SymId` | `0` | Zero extra; UTF-8 deduplicated by value |
| 27 | `TupleValue(Vec<Term>)` | `58` `ValTuple` | `extra_idx` | `[len: u32, items: TermId[len]]` | Immutable comptime tuple value |
| 29 | `RecordValue(Vec<(String, Term)>)` | `59` `ValRecord` | `extra_idx` | `[len: u32, (name: SymId, val: TermId)[len]]` | Preserves field names and order |
| 30 | `NominalValue { ty, variant, fields }` | `60` `ValNominal` | `extra_idx` | `[ty: TermId, variant_or_none: u32 (u32::MAX=None), len: u32, fields: TermId[len]]` | Uniformly carries nominal values, `Object` entry packs, and `meta.List<T>` values |
| 28 | `ListConcat { ty, parts }` | `61` `ValListConcat` | `extra_idx` | `[ty: TermId, len: u32, parts: TermId[len]]` | List-concatenation residual; normalizes to `ValNominal` once closed |
| 31a | `OptionalValue { ty, value: None }` | `62` `ValOptNone` | `ty: TermId` | `0` | Zero extra |
| 31b | `OptionalValue { ty, value: Some(v) }` | `63` `ValOptSome` | `extra_idx` | `[ty: TermId, value: TermId]` | Exact outer `Some` layer |
| 32a | `ErrorValue { ty, label: None, val }` | `64` `ValErrSuccess` | `extra_idx` | `[ty: TermId, value: TermId]` | Success branch or pending-inner value |
| 32b | `ErrorValue { ty, label: Some(l), val }` | `65` `ValErrLabel` | `extra_idx` | `[ty: TermId, label: TermId, value: TermId]` | Explicit error-label identity |
| 57a | `FunctionValue { decl, args: [] }` | `66` `ValFnNullary` | `decl: DeclId` | `0` | Zero extra |
| 57b | `FunctionValue { decl, args }` | `67` `ValFn` | `extra_idx` | `[decl: DeclId, len: u32, args: TermId[len]]` | Function-value identity (does not grant invocation authority) |
| 56 | `MethodValue(Box<TraitMethodIdentity>)` | `68` `ValMethod` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, iface_len: u32, method_len: u32, iface_args: TermId[..], method_args: TermId[..]]` | Preserves trait-method identity, not the selected `impl` body |
| 58 | `ClosureSnapshot { factory, args }` | `69` `ValClosureSnap` | `extra_idx` | `[factory: DeclId, len: u32, args: TermId[len]]` | Immutable captured constant-graph factory |
| 59 | `ClosureValue { ty, body, captures }` | `70` `ValClosure` | `extra_idx` | `[ty: TermId, body_sexpr: SymId, cap_len: u32, captures: TermId[cap_len]]` | Alpha-normalized staged closure value |
| 62 | `Value { store: u64, index: u64 }` | `71` `ValStoreHandle` | `extra_idx` | `[store_lo: u32, store_hi: u32, idx_lo: u32, idx_hi: u32]` | In-process opaque store handle only; explicitly rejected during `.flimg` serialization |

### 4.1.1 FLIM v8 Function Signature Tail and Collector Bitmap Protocol

In **FLIM v8**, ordinary `RawTag::Function` (`18`) signatures persist per-parameter collector flags directly inside their optional trailing words. Let `base_len = 2 + param_len + ceil(param_len / 16)` be the word count of the mandatory prefix `[result, param_len, param_tys..., packed_sorts...]`. The optional tail obeys four exact structural forms:

| Case | Explicit ABI? | Collector Entry / C Ellipsis? | Tail Word Layout (appended after `packed_sorts`) | Total Extra Words |
|---|---|---|---|---|
| 1 | No | Neither | *(omitted)* | `base_len` |
| 2 | Yes (`abi != SymId::EMPTY`) | Neither | `[abi: SymId]` | `base_len + 1` |
| 3 | Optional (`abi` or `SymId::EMPTY`) | C ellipsis only (`flags = 0b01`) | `[abi_or_empty: SymId, flags: u32]` | `base_len + 2` |
| 4 | Optional (`abi` or `SymId::EMPTY`) | Collector bitmap (`flags = 0b10` or `0b11`) | `[abi_or_empty: SymId, collector_bits: u32[ceil(param_len / 32)], flags: u32]` | `base_len + 2 + ceil(param_len / 32)` |

Normative rules governing the FLIM v8 tail:

1. **Omission and sentinel ABI**: When a function signature has neither an explicit ABI nor any collector/variadic entry, the entire tail is omitted (Case 1). When a signature has a collector entry or C ellipsis without an explicit ABI, the `abi` word stores `SymId::EMPTY` (`0`). Image relocation passes rewrite **only** the `abi` symbol word and never touch `collector_bits` or `flags`.
2. **Independent flag bits**: Whenever the tail carries a collector bitmap or C ellipsis, the final word is `flags: u32`:
   - **Bit 0 (`flags & 0b01`)**: C variadic ellipsis (`...` in `^attrs.abi(.c)` signatures) is present.
   - **Bit 1 (`flags & 0b10`)**: `collector_bits` bitmap is present immediately before `flags`.
   - Bits `0` and `1` are mutually independent (a signature may set `0b01`, `0b10`, or `0b11`). All higher bits (`flags >> 2`) must be zero.
3. **Bitmap indexing and shape validation**:
   - When bit 1 is set, `collector_bits` occupies exactly `W = ceil(param_len / 32)` scalar `u32` words.
   - Parameter `i` (`0 <= i < param_len`) maps to bit `(i % 32)` of word `collector_bits[i / 32]`.
   - **Strict rejection rules** (enforced identically at construction time and `.flimg` mount time):
     - An all-zero bitmap (`collector_bits.iter().all(|&w| w == 0)`) when bit 1 is set is **forbidden** (rejected as malformed).
     - Any set bit at an index `>= param_len` in the final word (`collector_bits[W - 1]` having bits set above `(param_len - 1) % 32`) is **forbidden**.
     - Pre-v8 `.flimg` images lacking this tail encoding are incompatible and **must be rebuilt**.
4. **Flurry collector vs. C ellipsis semantics**:
   - Flurry collector parameters (`...xs: CollectorType`) retain their full parameter domain type and 2-bit `Sort` slot in `param_tys` and `packed_sorts`.
   - C variadic ellipsis (`...`) does **not** occupy a fixed parameter slot in `param_len`, `param_tys`, or `packed_sorts`.
   - Type instantiation preserves all collector bits across substitution.
   - At a call site, the instantiated parameter domain determines whether the collector accepts positional arguments or attribute/named entries; the signature itself does not pre-fix an ordering over attribute entries.
   - **Angle-bracket vs. parenthesis application**:
     - For **ordinary functions**, angle-bracket application `f<...>` binds `where` clause parameters only, and subsequent parenthesis invocation `(...)` supplies positional inputs.
     - For **normal-form heads** (`NfFn`), angle-bracket application `Head<...>` supplies positional parameters directly.
     - Normal-form heads introduced through `const` bindings (such as `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`) preserve their full declaration signature, and `.flimg` mounting identifies collector entries directly from that persisted signature.

#### Concrete Word-Level Examples of FLIM v8 `Function` Encodings and Rejections

The following concrete encodings illustrate how `RawTag::Function` (`18`) packs parameter sorts, ABI symbols, collector bitmaps, and C variadic flags into `extra: [u32]`:

```text
Example 1 (Case 1 — ordinary Flurry fn, no ABI, no collectors):
  Signature: fn(u8, usize) -> bool
  extra = [
      TermId::BOOL (2),    -- result
      2,                   -- param_len = 2
      TermId::U8 (19),     -- param_tys[0]
      TermId::USIZE (25),  -- param_tys[1]
      0x0000_0000,         -- packed_sorts[0]: (Type=0) | (Type=0 << 2)
  ]  (total = 5 words; tail omitted completely)

Example 2 (Case 3 — C ABI variadic function):
  Signature: ^attrs.abi(.c) fn(fmt: *u8, ...) -> i32
  extra = [
      TermId::I32 (16),        -- result
      1,                       -- param_len = 1 (C ellipsis occupies NO fixed param slot!)
      TermId::TY_PTR_U8 (50),  -- param_tys[0]
      0x0000_0000,             -- packed_sorts[0]
      SymId("C"),              -- explicit ABI symbol (relocated on .flimg mount)
      0x0000_0001,             -- flags = 0b01 (bit 0 = C ellipsis, bit 1 = 0 no bitmap)
  ]  (total = 6 words)

Example 3 (Case 4 — Flurry collector NF head, no explicit ABI):
  Signature: pure comptime fn<...Es: meta.List<Type>> -> Type   (e.g., Tuple)
  extra = [
      TermId::TYPE (0),                 -- result
      1,                                -- param_len = 1 (collector keeps full domain & sort!)
      TermId(meta.List<Type>),          -- param_tys[0]
      0x0000_0001,                      -- packed_sorts[0]: Sort::ComptimeValue (1)
      SymId::EMPTY (0),                 -- sentinel ABI (no explicit ABI, untouched if empty)
      0x0000_0001,                      -- collector_bits[0]: bit 0 set (param 0 is a collector)
      0x0000_0002,                      -- flags = 0b10 (bit 1 = bitmap present, bit 0 = 0)
  ]  (total = 7 words)

Rejected Malformed Tails (rejected identically by `intern_term` AND `.flimg` mount validator):
  - Malformed A: flags = 0b10, param_len = 2, collector_bits = [0x0000_0000]
      -> REJECTED: all-zero collector bitmap is forbidden when bit 1 is set.
  - Malformed B: flags = 0b10, param_len = 2, collector_bits = [0x0000_0004]
      -> REJECTED: bit 2 set when param_len == 2 (out-of-range parameter index).
  - Malformed C: flags = 0b100 (bit 2 set)
      -> REJECTED: unknown reserved flag bits must be zero.
```

The surface-level distinction between ordinary function clause application and normal-form head positional application is shown directly in idiomatic Flurry:

```flurry
-- Ordinary generic function: `<...>` binds `where` clauses, `(...)` supplies positional inputs
fn pair_with(x: T, y: U) -> Tuple<T, U>
where
    T,
    U,
{
    (x, y)
}

-- Normal-form head: `<...>` supplies positional parameters directly into the collector
pure comptime fn TaggedList<...Ts: meta.List<Type>> -> Type {
    Tuple<.Es = Ts>
}

fn call_site_distinction() -> void {
    let p = pair_with<u8, bool>(7, true);     -- `<u8, bool>` binds where clauses; `(7, true)` calls fn
    let ty = comptime TaggedList<u8, bool>;   -- `<u8, bool>` directly feeds positional collector `...Ts`
}
```

#### Bit-Packing Worked Reference for Zero-Extra and Canonical Value Tags

- **`Hole` (`36`)**: `data = ((sort as u32) << 16) | (index as u32)`. Example: `Hole { index: 2, sort: Sort::Runtime (2) }` → `data = 0x0002_0002` (0 extra words).
- **`Bound` (`37`) vs. `BoundLarge` (`38`)**: `data = ((sort as u32) << 30) | ((depth as u32) << 14) | (index & 0x3FFF)`. Example: `Bound { depth: 1, index: 3, sort: Sort::Type (0) }` → `data = (0 << 30) | (1 << 14) | 3 = 0x0000_4003`. Whenever `depth > 0xFFFF` or `index > 0x3FFF`, the constructor transparently routes to `BoundLarge` (`38`) with `[depth, index, sort as u32]`.
- **`ValIntBig` (`53`)**: `-0x1_0000_0000` (`-2^32`, outside `i32` range) → `extra = [0x8000_0002, 0x0000_0000, 0x0000_0001]` (`bit31 = 1` negative, `limb_len = 2`, little-endian limbs `[0, 1]`). By contrast, `-1` fits in `i32` and MUST be encoded as pre-interned `TermId::VAL_INT_NEG1` (`ValIntI32`, `data = 0xFFFF_FFFF`).
- **`ValBitVec` (`55`)**: A 5-bit vector with value `0b10110` (`22`) → `extra = [5, 0x0000_0016]`; bits `5..31` are masked with `& 0x0000_001F` before hashing so two mathematically identical 5-bit vectors never diverge on dirty high bits.

### 4.1.2 Normalization & Rejection Invariants Across Semantic Families

To guarantee canonical `TermId` identity (`a == b` iff structurally equal), every constructor enforces strict normalization **before** hashing or probing `Shard`:

- **`ErrorResult` (`19`)**:
  - Nested `ErrorResult { errors: E1, result: ErrorResult { errors: E2, result: R } }` is flattened to `ErrorResult { errors: sort_dedup(E1 ∪ E2), result: R }`.
  - If the resulting `errors` list is empty (`len == 0`), construction collapses directly to `result` (`![] T == T`), directly powering the default-allocator zero-`AllocErr` paradigm (`!DecideAllocErr(DefaultAllocator.default) T == T`).
- **`DeferredErrorResult` (`20`)**: Known concrete error layers are hoisted into an enclosing `ErrorResult`, leaving only the genuinely deferred error-row expression in `errors_list`.
- **`Computation` (`21`)**: Effect rows preserve explicit handler layer ordering and **never** deduplicate effect operations without semantic proof (since two nested handlers for the same effect operation are observationally distinct).
- **`Optional` (`3`)**: Never flattens `??T` into `?T`; each `Optional` layer is semantically and ABI-observable.
- **Function purity / unsafety (`7`, `8`)**: `UnsafeFunction` and `PureFunction` are mutually exclusive; attempting to wrap one inside the other is rejected at construction.
- **`ValIntI32` (`52`) vs. `ValIntBig` (`53`)**: Every integer representable in `i32::MIN..=i32::MAX` MUST use `ValIntI32` (never `ValIntBig`). Consequently, `ValIntBig` always has `limb_len >= 1`, no trailing zero limb (`limbs[limb_len - 1] != 0`), and never encodes `0` (so zero has a single canonical representation: `TermId::VAL_INT_0`).
- **`ValDecimal` (`54`)**: Retains the value sign bit (`b31`, distinguishing `-0.0` from `+0.0`), exponent sign bit (`b30`), and exact base-2^32 exponent magnitude without rounding to binary IEEE floats.
- **`ValBitVec` (`55`)**: For bit-widths not divisible by 32, all unused high bits in the final word `words[ceil(width/32) - 1]` are masked to `0` prior to hashing and storage.
- **`ValListConcat` (`61`)**: Whenever all parts in `parts` become closed `ValNominal` list values, construction eagerly concatenates and normalizes to a single canonical `ValNominal` (`60`).
- **`ValStoreHandle` (`71`)**: Represents an in-process opaque handle to a live compiler store (`(store: u64, index: u64)`). It is strictly forbidden from escaping into persisted `.flimg` files; the serializer explicitly rejects any reachable `ValStoreHandle` with a hard serialization error rather than emitting dangling process-local handles.

### 4.2 `Sort` Query and O(1) Classification

`pool.sort(id: TermId) -> Sort` executes via a single constant-time jump table indexed by `RawTag` (with zero recursive traversal; only `ComptimeCall` reads a single word `extra[1]`—its declared result domain `ty`—and maps it via `Sort::of_comptime_domain(ty)`):

| `RawTag` Group | Resulting `Sort` | Memory Accesses |
|---|---|---|
| `Primitive`, `PrimitiveBitVec`, `DomainMarker`, `Optional`, `Pointer`, `Lift`, `ComptimeFunction`, `UnsafeFunction`, `PureFunction`, `NfFn`, `NominalNullary`, `Nominal`, `TraitObjNullary`, `TraitObj`, `NormalFormType`, `Function`, `ErrorResult`, `DeferredErrorResult`, `Computation`, `ContextualClosure`, `Closure`, `Tuple`, `Record`, `FieldType`, `VariantFieldType`, `AssociatedType`, `AssociatedTypeCall`, `CodeExpr`, `CodePattern`, `RigidType`, `TypeCore` | `Sort::Type` | 1 (`tags[idx]`, or 0 for `id < 64`) |
| `NormalFormValue`, `RigidValue`, `AssociatedValue`, `ClosureContextValue`, `ValUnit`, `ValBool`, `ValChar`, `ValFloat16`, `ValBFloat16`, `ValFloat32`, `ValFloat64`, `ValIntI32`, `ValIntBig`, `ValDecimal`, `ValBitVec`, `ValString`, `ValSymbol`, `ValTuple`, `ValRecord`, `ValNominal`, `ValListConcat`, `ValOptNone`, `ValOptSome`, `ValErrSuccess`, `ValErrLabel`, `ValFnNullary`, `ValFn`, `ValMethod`, `ValClosureSnap`, `ValClosure`, `ValStoreHandle` | `Sort::ComptimeValue` | 1 (`tags[idx]`, or 0 for `id < 64`) |
| `NormalFormRuntime`, `RigidRuntime`, `RuntimeGlobal`, `RuntimeField` | `Sort::Runtime` | 1 (`tags[idx]`) |
| `Hole` (`36`), `Bound` (`37`) | Unpack inline 2-bit `Sort` from `data` (`(data >> 16) & 3` for `Hole`, `data >> 30` for `Bound`) | 2 (`tags[idx]`, `data[idx]`) |
| `BoundLarge` (`38`) | Unpack `extra[2]` | 3 (`tags`, `data`, `extra[2]`) |
| `ComptimeCall` (`33`) | `Sort::of_comptime_domain(extra[1])` | 3 (`tags`, `data`, `extra[1]`) |

### 4.3 Zero-Special-Case Verification for `Tuple` and `meta.List<Type>`

Within `SemanticPool`, built-in `Tuple` and `meta.List<Type>` share the exact same representation and code paths as every user-defined normal-form head:

- **`meta.List<Type>`**:
  ```text
  NormalFormType { head: DeclId(meta.List), args: [TermId::TYPE] }
  ```
- **List value `[i32, bool]`**:
  ```text
  ValNominal {
      ty: TermId(meta.List<Type>),
      variant: u32::MAX,
      fields: [TermId::I32, TermId::BOOL],
  }
  ```
- **`Tuple<i32, bool>`**:
  ```text
  NormalFormType {
      head: DeclId(builtin.Tuple),
      args: [TermId(ValNominal([i32, bool]))],
  }
  ```

Consider a user-defined normal-form head with a custom collector in Flurry:

```flurry
-- Built-in Tuple declaration (in builtin package centralized binding layer)
-- pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

-- User-defined normal-form head using an ordinary comptime collector
struct TypePack where T {
    items: meta.List<T>,
}

pure comptime fn TaggedRow<...Fields: meta.List<Type>> -> Type {
    -- Normal-form head: identity is preserved as NormalFormType(TaggedRow, [Fields])
    -- and never eagerly expanded to another type.
    Tuple<.Es = Fields>
}
```

In `SemanticPool`:

1. `TaggedRow<i32, bool>` is stored as `NormalFormType { head: DeclId(TaggedRow), args: [TermId(ValNominal([i32, bool]))] }`—structurally identical in layout, hashing, interning, equality, and caching to `Tuple<i32, bool>`.
2. `SemanticPool` has **zero knowledge** of the names `Tuple`, `List`, or `Array` and performs zero name-based branching.
3. Layout roles (`normal_forms::Role`, e.g., product layout for `Tuple`, fixed-size contiguous array layout for `Array`) are stored strictly as declaration metadata inside `Fcu`'s `DenseDeclTable` and queried exclusively by `layout` and `ptc` when layout authority is required.
4. Notice also that `Tuple<.Es = Fields>` supplies an already-collected list by named parameter binding rather than re-spreading `Tuple<...Fields>`—producing the exact same `NormalFormType { head: DeclId(builtin.Tuple), args: [Fields] }` term directly.

---

## 5. Two-Layer Runtime-Dependent Type Representation (`TypeRef`) and `OpenInstanceKey` Canonicalization

### 5.1 Two-Layer Separation: `core: TermId` + `env: RuntimeEnvId`

This section implements the semantic contract of [`docs/compilation/runtime-dependent-types.md`](../runtime-dependent-types.md) and [`AGENTS.md` §5](../../../AGENTS.md): **runtime-dependent types use an internable holed structural core paired with a reference-side substitution; sharing a core never implies full type equality, and environment delivery / accessibility is tracked independently**.

```rust
/// Single runtime substitution entry (compactly encoded in `PoolLocal.extra` as 2 `u32` words
/// in wire form; 3 `u32` words unpacked in `#[repr(C)]` register form).
/// Strictly separated from call-site access paths (`EnvironmentPlan`): expresses ONLY object
/// identity, never object contents or runtime memory addresses.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeAtom {
    /// Kind discriminant (u8) + auxiliary bits:
    /// - 0: Global -> `a = GlobalRuntimeId`, `b = 0` (e.g., `std.mem.DefaultAllocator.default`)
    /// - 1: Rigid  -> `a = DeclId` (enclosing generic function's `quote` parameter), `b = 0`
    /// - 2: Bound  -> `a = depth: u32`, `b = param_index: u32` (`quote` parameter in function telescope)
    /// - 3: Local  -> `a = owner_unit_or_instance: u32`, `b = local_slot: u32` (body local / local default)
    /// - 4: Field  -> `a = base_hole_or_atom_idx: u32`, `b = field_index: u32` (field address identity
    ///                derived from an earlier atom within the same `RuntimeEnv`)
    pub kind: u32,
    pub payload_a: u32,
    pub payload_b: u32,
}
```

#### Wire Encoding and Invariants of `RuntimeAtom`

Each interned `RuntimeEnvId` points to an immutable array of `RuntimeAtom` entries ordered by hole index (`env[i]` supplies the runtime identity for `Hole(i, Sort::Runtime)` inside `TypeRef.core`):

| `kind` | Variant | `payload_a` | `payload_b` | Identity Scope & Semantics |
|---:|---|---|---|---|
| `0` | `Global` | `GlobalRuntimeId` | `0` | Process- and package-wide canonical singleton (e.g., `std.mem.DefaultAllocator.default`, module-level `static`). Admitted directly inside `core` via `RawTag::RuntimeGlobal`, and also valid inside `RuntimeEnv` when a generic holed core is instantiated with a global singleton. |
| `1` | `Rigid` | `DeclId` | `0` | Rigid `quote` parameter introduced by an enclosing generic declaration at its definition site. |
| `2` | `Bound` | `depth: u32` | `param_index: u32` | Bound `quote` parameter inside a dependent function signature telescope. |
| `3` | `Local` | `owner_unit_or_instance: u32` | `local_slot: u32` | Immutable local binding or local default value inside a concrete function body or open instance. Never permitted inside `core: TermId`. |
| `4` | `Field` | `base_hole_or_atom_idx: u32` | `field_index: u32` | Stable projected field address identity relative to an earlier atom (`base_hole_or_atom_idx < current_index`) within the same `RuntimeEnv`, guaranteeing acyclic topological order. |

#### Zero Overhead for 95%+ Ordinary Types and Default-Allocator Containers

- Plain types (`i32`, `*u8`, `JsonErr`, `str`) and default-allocator containers (`Vec<u8, DefaultAllocator, DefaultAllocator.default>`, `String<DefaultAllocator, DefaultAllocator.default>`) contain **zero local `Hole`s**.
- Because `std.mem.DefaultAllocator.default` is registered as a canonical global singleton (`RawTag::RuntimeGlobal(DEFAULT_ALLOC_ID)`), it is embedded directly in `core: TermId`.
- Every occurrence of `Vec<u8, DefaultAllocator, DefaultAllocator.default>` across the entire workspace has the exact representation `TypeRef { core, env: RuntimeEnvId::EMPTY }`, incurring zero substitution-table allocations, zero environment lookups, and zero memory overhead over a non-dependent type.

#### Custom Local Runtime Dependencies: Sharing `core`, Separating `env`

Consider two local arenas or two calibration sensors in the same function:

```flurry
fn demo_two_arenas() -> !std.mem.AllocErr void {
    let a1 = Arena.new()!;
    let a2 = Arena.new()!;

    let first_vec = std.collections.Vec<u8, .A = Arena, .allocator = a1.ref>.new();
    let second_vec = std.collections.Vec<u8, .A = Arena, .allocator = a2.ref>.new();
    let alias_vec = std.collections.Vec<u8, .A = Arena, .allocator = a1.ref>.new();

    -- Valid: `first_vec` and `alias_vec` share identical `core` AND identical `env` (`a1.ref`).
    swap_vecs(first_vec.ref, alias_vec.ref);

    -- Rejected at compile time: `first_vec` and `second_vec` share `core`
    -- (`Nominal(Vec, [U8, Arena, Hole(0)])`) but carry distinct `env` handles
    -- (`RuntimeEnvId(101)` vs. `RuntimeEnvId(102)`).
    -- swap_vecs(first_vec.ref, second_vec.ref);  -- ERROR: type mismatch on runtime dependency
}
```

Inside `SemanticPool`, both `first_vec` and `second_vec` share a **single 4-byte `core: TermId`** across every thread and every function in the entire program:

```text
Shared core (interned once globally):
  core = Nominal(Vec, [U8, NominalNullary(Arena), Hole(0, Runtime)])

Reference-side environments (interned in env_shards):
  first_vec.env  = env_pool.intern([RuntimeAtom::Local(fn_demo, slot_a1)]) -> RuntimeEnvId(101)
  second_vec.env = env_pool.intern([RuntimeAtom::Local(fn_demo, slot_a2)]) -> RuntimeEnvId(102)
  alias_vec.env  = env_pool.intern([RuntimeAtom::Local(fn_demo, slot_a1)]) -> RuntimeEnvId(101)
```

#### Structural Equality vs. Semantic Inequality Rules

1. **Positive structural identity (O(1) single 64-bit compare)**:
   - `first_vec.ty == alias_vec.ty` evaluates `(core == core) && (RuntimeEnvId(101) == RuntimeEnvId(101))` → **`true`** in a single 64-bit register comparison!
2. **Distinguishing distinct runtime identities (zero false unification)**:
   - `first_vec.ty == second_vec.ty` evaluates `(core == core) && (RuntimeEnvId(101) == RuntimeEnvId(102))` → **`false`**. Sharing `core` never misidentifies two differently rooted dependent types as equal.
3. **Inequality is not a final semantic refutation**:
   - Following [`docs/compilation/runtime-dependent-types.md`](../runtime-dependent-types.md), `first_vec.ty != other.ty` only proves that structural identity did not fast-path succeed; it **never** immediately concludes permanent semantic inequality when associated types, `ComptimeCall` residuals, or PTC equality hypotheses are in scope. Those cases delegate to `ptc` and associated-type reduction.

#### Same-Origin Aliasing Fidelity and Prohibition on Over-Merging

When constructing a holed `core` for a composite structure or signature:

- **Same-origin preservation**: For `SensorPair<calibration>` containing `first: Sensor<calibration>` and `second: Sensor<calibration>`, both occurrences refer to the same external runtime identity and **must** map to the **same** hole `Hole(0, Runtime)` in `core` (with a 1-element `env = [calibration]`).
- **Distinct-origin preservation**: Two distinct runtime objects `a1` and `a2` **must** map to **distinct** holes `Hole(0, Runtime)` and `Hole(1, Runtime)` (with a 2-element `env = [a1, a2]`). The compiler is strictly forbidden from collapsing distinct objects into one hole in pursuit of higher `core` sharing, because doing so would silently forge an aliasing equality that does not hold.
- **Mutable `var` rejection boundary**: Reassignable local `var` bindings do not have a single stable identity across reassignments and cannot be admitted directly as a `RuntimeAtom::Local` without first binding an immutable `let` snapshot:

```flurry
fn invalid_mutable_dependency() -> void {
    let arena_a = Arena.new_unchecked();
    var active: *Arena = arena_a.ref;
    -- Rejected: mutable `var` binding `active` cannot supply a stable `quote` runtime identity;
    -- compiler does not synthesize a hidden snapshot copy.
    -- let v = std.collections.Vec<u8, .A = Arena, .allocator = active>.new();

    -- Valid: snapshot the pointer into an immutable `let` binding first.
    let fixed = active;
    let v = std.collections.Vec<u8, .A = Arena, .allocator = fixed>.new();
}
```

#### Lazy Substitution Composition (`compose_env`)

When an outer `TypeRef { core, env: σ }` crosses a binder substitution `θ` (for example, instantiating a generic method return type or substituting through a dependent function telescope):

1. `core` is **never traversed, rebuilt, or re-interned**—regardless of how deeply nested `core` is (even if `core` is a 40-node nested container/closure/error type).
2. The compiler applies capture-avoiding substitution `θ` **only** to the short atom vector `σ` (typically 1–2 elements), producing `env' = env_pool.intern(compose(σ, θ))`.
3. The result is `TypeRef { core, env: env' }`.

This reduces dependent substitution cost from **O(|core|)** to **O(|env|)**—typically 1–2 array elements—while keeping `core` 100% shared.

```text
Example 1 — Simple binder instantiation:
  `fn make_buf(quote a: lift *Arena) -> Vec<u8, Arena, a>` at call site `a := local_a1.ref`
  Declared return TypeRef:
    core = Nominal(Vec, [U8, NominalNullary(Arena), Hole(0, Runtime)])
    env  = [RuntimeAtom::Bound { depth: 0, param_index: 0 }]

  Call-site substitution θ = { Bound(0, 0) ↦ Local(caller, slot_a1) }:
    core' = core  (0 work, 0 allocations!)
    env'  = compose([Bound(0, 0)], θ) = env_pool.intern([Local(caller, slot_a1)])
  Result: TypeRef { core, env: env' }

Example 2 — Projected `RuntimeAtom::Field` preserving topological acyclicity:
  Suppose `ctx` holds two arena fields (`ctx.primary`, `ctx.scratch`), and a helper returns a pair
  whose first component depends on `ctx.primary` and whose second depends on `ctx.scratch`:
    core = Nominal(Pair, [
               Nominal(Vec, [U8, Arena, Hole(1, Runtime)]),
               Nominal(Vec, [U8, Arena, Hole(2, Runtime)]),
           ])
    env  = [
               0: RuntimeAtom::Local { owner: fn_run, local_slot: slot_ctx },
               1: RuntimeAtom::Field { base_atom: 0, field_index: 0 },  -- ctx.primary
               2: RuntimeAtom::Field { base_atom: 0, field_index: 1 },  -- ctx.scratch
           ]
  Invariant: every `Field` atom strictly references `base_atom < current_index`, ensuring
  single-pass left-to-right `compose_env` without cycle detection or fixpoint loops.
```

#### Rejection & Soundness Boundary Matrix (`TypeRef` & `OpenInstanceKey`)

| Boundary Case | Why It Is Soundness-Critical | Required Compiler Behavior |
|---|---|---|
| Comparing `a.core == b.core` instead of `a == b` | Two `Vec<u8, Arena, a1.ref>` and `Vec<u8, Arena, a2.ref>` share identical `core` | **Forbidden** for type equality; permitted only for body-layout caching (§7.2) |
| Passing mutable `var` directly as `quote` identity | Stack slot mutates across reassignments; identity is unstable | **Rejected** with diagnostic advising an immutable `let` binding; never synthesizes hidden copy |
| Collapsing distinct atoms `a1, a2` into one `Hole(0)` | Forges false `Id<a1> == Id<a2>` aliasing proof | **Forbidden**; distinct atoms always receive distinct hole indices (`Hole(0) != Hole(1)`) |
| Abstracting `DefaultAllocator.default` into `Hole(0)` | Breaks `Id<allocator> == Id<DefaultAllocator.default>`, falsely re-introducing `AllocErr` | **Forbidden**; `RuntimeGlobal` is preserved verbatim in `core` and `OpenInstanceKey` |
| Storing call-site `Local` in `OpenInstanceKey` | Reintroduces 98% cache-miss avalanche across call sites | **Forbidden**; all non-global atoms must be alpha-canonicalized left-to-right into `Hole(0..k)` |

#### Independent Environment Delivery Planning (`EnvironmentPlan`)

`TypeRef` answers strictly one question: *"which runtime identity does this type depend on?"* It does **not** record how to materialize a pointer to that object at each operation site, whether the object is initialized, which lifetime generation it belongs to, or which scope owns its `Drop` cleanup. All reachability, initialization, move/generation, and drop-delivery obligations are recorded and verified independently via `EnvironmentPlan` in `BodyIr` and `FnVerify` (see [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) and [`04-downstream-no-package.md`](04-downstream-no-package.md)).

---

### 5.2 `OpenInstanceKey` Canonicalization: Raising Open-Function Cache Hit Rate from ~2% to >90%

Allocator-parametric container methods across `std.collections.Vec`, `std.string.String`, and `json_kit` (`JsonDoc`, `JsonWriter`) are elaborated as open functions whose return error row depends on the supplied allocator identity via `std.mem.DecideAllocErr(allocator)`. To achieve near-100% cache reuse without compromising soundness, `Fcu.open_instance_table` is keyed by a **canonical content-addressed `OpenInstanceKey`**:

```rust
/// Cross-function, cross-thread shared specialization cache key stored in `Fcu.open_instance_table`.
/// Eliminates the cache avalanche caused by call-site local `RuntimeId` and caller-private `Rigid` atoms!
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpenInstanceKey {
    /// Source declaration ID of the open function.
    pub owner: DeclId,
    /// Canonicalized declaration arguments (`&[TermId]`):
    /// - `RuntimeGlobal` (e.g., `DefaultAllocator.default`) is preserved VERBATIM!
    /// - All non-global runtime dependencies (`Local`, caller `RigidRuntime`, `RuntimeField` roots)
    ///   are deterministically alpha-canonicalized in left-to-right first-appearance order into
    ///   `Hole(0, Runtime)`, `Hole(1, Runtime)`, ...
    /// - Strictly preserves alias equivalence classes: if two arguments name the same call-site
    ///   runtime object, both map to the same `Hole(k)`; if they name distinct objects, they map
    ///   to distinct `Hole(i) != Hole(j)`!
    pub decl_inputs: ExtraSlice,     // &[TermId]
    /// Canonicalized ordinary staged arguments (`OptTermId::NONE` marks a runtime ordinary argument).
    pub ordinary_inputs: ExtraSlice, // &[OptTermId]
    /// Call signature canonicalized under the exact same alpha-renaming map.
    pub signature: TermId,
    /// Domain type of each abstracted `Hole(0..k)` (e.g., `[Lift(*ArenaAllocator)]`), likewise canonicalized.
    pub hole_domains: ExtraSlice,    // &[TermId]
}
```

#### Deterministic Alpha-Canonicalization Algorithm

Given a call site invoking open declaration `owner` with concrete `TypeRef` arguments:

1. Initialize an empty ordered map `alpha: SmallVec<[(RuntimeAtom, u16); 4]>` and output vector `hole_domains: SmallVec<[TermId; 4]>`, plus a call-site environment builder `call_env: SmallVec<[RuntimeAtom; 4]>`.
2. Traverse `(decl_inputs, ordinary_inputs, signature)` in deterministic left-to-right pre-order:
   - Whenever a `RuntimeAtom::Global(gid)` is encountered: emit `RawTag::RuntimeGlobal(gid)` verbatim into the canonical `TermId`. **Do not** add it to `alpha` or `call_env`.
   - Whenever any non-global `RuntimeAtom` (`Local`, caller `Rigid`, `Bound`, or `RuntimeField` rooted at a non-global atom) is encountered:
     - Look up the atom in `alpha`.
     - If already present at index `k`, emit `Hole(k, Sort::Runtime)`.
     - If absent, assign `k = alpha.len() as u16`, push `(atom, k)` to `alpha`, push `atom` to `call_env`, canonicalize the atom's lifted domain type and push it to `hole_domains`, and emit `Hole(k, Sort::Runtime)`.
   - Notice that `RuntimeField { base, index }` over an already-canonicalized root `base` preserves the structural field projection over `Hole(base_k)` when appropriate, keeping field-disjoint vs. same-field identity exact.
3. Intern `call_env` in `env_shards` to obtain `call_site_env: RuntimeEnvId` (stored on the caller's `BodyIr` `Call` instruction), and assemble `OpenInstanceKey { owner, decl_inputs, ordinary_inputs, signature, hole_domains }`.

#### End-to-End Walkthrough Across Three Representative Scenarios

##### Scenario A — Default Global Allocator: `Vec<u8, DefaultAllocator, DefaultAllocator.default>.push()`

```flurry
-- Inside std.collections.Vec (idiomatic Flurry allocator-parametric API)
fn push(*self, value: T) -> !std.mem.DecideAllocErr(allocator) void
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    std.mem.deliver_alloc<allocator>(self.push_fallible(value))
}
```

- At every call site using the default allocator, `allocator` is `RawTag::RuntimeGlobal(DEFAULT_ALLOC)` and is **not** abstracted into a `Hole`.
- Inside `std.mem.is_default_allocator(allocator)` / `std.mem.DecideAllocErr(allocator)`, the compile-time identity check `Id<RuntimeGlobal(DEFAULT_ALLOC)> == Id<RuntimeGlobal(DEFAULT_ALLOC)>` evaluates strictly to **`true`**.
- `DecideAllocErr(DefaultAllocator.default)` evaluates to the empty error row `[]`, which `ErrorResult` (§4.1.2) collapses to plain `void` (zero `AllocErr`, with OOM routed to `builtin.control.runtime_abort()`).
- Hundreds of call sites across every module produce the **exact same `OpenInstanceKey`** (with `hole_domains = []` and `call_site_env = RuntimeEnvId::EMPTY`) → **100% cache hit** on one single specialized instance!

##### Scenario B — Custom Local Allocator: `Vec<u8, Arena, arena.ref>.push()` Called Across 50 Distinct Functions

- In function `foo()`, `let a1 = Arena.new()!` yields alpha map `{ Local(foo, a1) ↦ Hole(0) }`, `hole_domains = [Lift(*Arena)]`, and `call_site_env = [Local(foo, a1)]`.
- In function `bar()`, `let a2 = Arena.new()!` yields alpha map `{ Local(bar, a2) ↦ Hole(0) }`, `hole_domains = [Lift(*Arena)]`, and `call_site_env = [Local(bar, a2)]`.
- Both calls produce a **bitwise-identical `OpenInstanceKey`**!
- `foo()` elaborates the open instance once, producing a single shared `BodyIr` and `FnVerificationSummary` parameterized by one implicit environment parameter `Hole(0): lift *Arena`.
- `bar()` and all 48 remaining call sites achieve a **100% cache hit** on that single `OpenInstanceId`.
- **Soundness of `DecideAllocErr`**: Because `Hole(0)` represents an abstract non-global runtime dependency, `Id<Hole(0)> == Id<RuntimeGlobal(DEFAULT_ALLOC)>` cannot be proven true and evaluates strictly to **`false`** per contract—preserving `![AllocErr]` in the return type with zero semantic drift!
- **Runtime correctness**: Each caller's `BodyIr` `Call` instruction stores both the shared `OpenInstanceId` and its own `call_site_env: RuntimeEnvId` (`foo` passes `[a1.ref]`, `bar` passes `[a2.ref]`), guaranteeing each call passes its exact live `Arena` pointer at runtime.

##### Scenario C — Dual-Container Alias Distinction: `transfer(src: *Vec<u8, Arena, a1>, dst: *Vec<u8, Arena, a2>)`

```flurry
fn transfer(
    src: *std.collections.Vec<u8, .A = Arena, .allocator = a1>,
    dst: *std.collections.Vec<u8, .A = Arena, .allocator = a2>,
) -> !std.mem.AllocErr void
where
    quote a1: lift *Arena,
    quote a2: lift *Arena,
{
    -- Implementation may inspect `Id<a1> == Id<a2>` or perform arena-aware transfer
    dst.append_from(src)!;
}
```

- **Call site 1 (same arena: `a1` and `a2` both bound to `arena_x.ref`)**:
  - Canonicalized as `(Hole(0), Hole(0))`, `hole_domains = [Lift(*Arena)]`, `call_site_env = [Local(caller, arena_x)]`.
  - Within this specialization, `Id<Hole(0)> == Id<Hole(0)>` is provably **`true`**, enabling same-arena fast paths and accurate aliasing proofs.
- **Call site 2 (distinct arenas: `arena_x.ref` vs. `arena_y.ref`)**:
  - Canonicalized as `(Hole(0), Hole(1))`, `hole_domains = [Lift(*Arena), Lift(*Arena)]`, `call_site_env = [Local(caller, arena_x), Local(caller, arena_y)]`.
  - Distinct hole indices prevent false aliasing proofs and preserve memory-effect disjointness/alias analysis.

#### Quantified Impact

In `complex/flurry`, open-function call sites over `Vec`, `String`, `JsonDoc`, and `JsonWriter` exhibit extremely high structural repetition once caller-local `RuntimeId`s are alpha-canonicalized. Replacing legacy `InstanceKey` with `OpenInstanceKey` lifts the open-function cache hit rate from **~2% to >90%** and reduces total open-function elaborations by **10x–20x**.

---

## 6. Ephemeral Inference and Persistent Pool Boundary (`InferenceArena` → `SemanticPool`)

Elaboration and type inference are interleaved with compile-time evaluation (see [`docs/compilation/staging-and-freezing.md`](../staging-and-freezing.md) and [`docs/compilation/candidate-solving.md`](../candidate-solving.md)). A core soundness invariant of `AGENTS.md` §5 is that **active inference metavariables, pending waiters, and speculative candidate transactions must never be frozen or leaked into `SemanticPool`**.

`InferenceArena<'bump>` enforces this boundary strictly inside the lifetime of a single `UnitElab<'pt>`:

```rust
/// Dense inference metavariable ID strictly local to a single `UnitElab<'pt>` lifetime.
/// Zero global atomic counters!
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MetaId(pub u32);

/// 32-bit handle pointing to an `InferTerm` node inside `UnitElab`'s per-unit `BumpArena`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InferTermId(pub u32);

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum InferTerm<'bump> {
    /// Already-frozen canonical type reference (8B, borrowed directly from `SemanticPool` with zero cloning).
    Frozen(TypeRef),
    /// Local unification metavariable within the current analysis unit.
    Meta(MetaId),
    /// Deferred frame substitution: `template` is an interned `TermId` containing `Bound` slots,
    /// while `args` are still under active inference.
    Instantiate {
        template: TermId,
        env: RuntimeEnvId,
        args: &'bump [InferTermId],
    },
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MetaSlot {
    sort: Sort,
    flags: u8,          // bit0 = reserved_for_producer
    _pad: u16,
    assigned: u32,      // u32::MAX = Unassigned, otherwise `InferTermId`
}

/// Replaces legacy `Arc<BTreeMap<MetaId, Variable>>`:
/// zero-clone speculative solver with O(writes) rollback.
pub struct InferenceArena<'bump> {
    bump: &'bump BumpArena,
    vars: Vec<MetaSlot>,
    terms: Vec<InferTerm<'bump>>,
    /// Speculative trial undo log: each `assign` appends only 8 bytes `(MetaId, prev_assigned)`.
    undo_log: Vec<(MetaId, u32)>,
}
```

### 6.1 Four Core Architectural Guarantees

#### 1. Compile-Time Type-Level Leak Prevention

`SemanticPool` has **no `RawTag::Meta` variant** and no representation for `InferTermId`. Because `TermId` and `InferTermId` are distinct Rust newtypes, the Rust type checker statically prevents any inference routine from ever interning an unresolved `MetaId` or partial `InferTerm::Instantiate` into `SemanticPool`.

#### 2. Zero-Allocation Speculative Trials (`checkpoint` / `rollback` / `commit`)

Candidate solving (trait implementation selection, overload disambiguation, coercion probing) frequently explores multiple nested speculative branches before committing one winner. `InferenceArena` executes arbitrarily nested trials with **zero heap clones**:

```text
Step 1: let cp1 = infer.checkpoint();
        // Records (undo_len = 0, vars_len = 4, terms_len = 9) -- 0 bytes allocated!

Step 2: Try Candidate A:
        - fresh_meta()          -> MetaId(4) pushed to `vars` (vars_len = 5)
        - assign(MetaId(2), t1) -> undo_log.push((MetaId(2), u32::MAX)); vars[2].assigned = t1
        - Nested trial cp2 = infer.checkpoint(); // (undo_len = 1, vars_len = 5, terms_len = 11)
        - assign(MetaId(4), t2) -> undo_log.push((MetaId(4), u32::MAX)); vars[4].assigned = t2
        - Nested obligation fails -> infer.rollback(cp2):
            pop (MetaId(4), u32::MAX) -> vars[4].assigned = u32::MAX
            truncate vars to 5, terms to 11
        - Candidate A fails overall -> infer.rollback(cp1):
            pop (MetaId(2), u32::MAX) -> vars[2].assigned = u32::MAX
            truncate vars to 4, terms to 9  (MetaId(4) vanishes cleanly)

Step 3: Try Candidate B:
        - assign(MetaId(2), t3) -> succeeds!
        - Commit: simply drop `cp1` (0 cycles; undo_log can be cleared once outer transaction depth == 0).
```

- **Checkpoint cost**: reading three `usize` lengths (**0 bytes allocated**).
- **Rollback cost**: **O(writes inside the aborted branch)**—typically 1–5 array writes—completely replacing legacy `Arc::make_mut(&mut BTreeMap)`.
- **Commit cost**: **0 cycles** (discarding the checkpoint struct).

#### 3. Single-Pass Freezing Barrier (`freeze`)

Only after all type, trait, and comptime obligations for an expression, call, or declaration signature have been discharged does `UnitElab` cross the boundary into `SemanticPool` via:

```rust
pub fn freeze(
    &self,
    pool: &SemanticPool,
    tid: ThreadId,
    root: InferTermId,
) -> Result<TypeRef, InferenceError>
```

Execution steps of `freeze`:

1. **Fast path**: If `terms[root]` is already `InferTerm::Frozen(ty_ref)`, return `Ok(ty_ref)` immediately with zero work.
2. **Iterative post-order expansion**: Traverse `Meta` chains (with occurs/cycle detection) and `InferTerm::Instantiate { template, env, args }` nodes using an explicit stack (no Rust stack overflow on deep types), performing capture-avoiding de Bruijn `Bound` substitution into `template`.
3. **Runtime dependency separation**: Abstract any local runtime dependencies encountered during expansion into `Hole(k, Sort::Runtime)` inside `core` and collect their `RuntimeAtom` entries into a canonical `RuntimeEnvId` (while keeping `RuntimeGlobal` singletons inline in `core`).
4. **Atomic failure / zero pool pollution**: If **any** reachable `MetaId` remains unassigned (`assigned == u32::MAX`), `freeze` aborts immediately with `Err(InferenceError::Unresolved(id))` **before** publishing partial or malformed signatures—leaving `SemanticPool` completely unpolluted.
5. **Intern and return**: Intern the canonical normalized `core: TermId` and `env: RuntimeEnvId` via `pool.intern_term(tid, ...)` and return `Ok(TypeRef { core, env })`.

#### 4. O(1) Analysis-Unit Deallocation

Once the current `AnalUnit` completes and emits its frozen declaration signature, `BodyIr`, and `FnVerificationSummary` into `Fcu`, the worker calls `bump.reset()` and clears the reusable `vars`/`terms`/`undo_log` vectors (retaining backing capacity for the next `AnalUnit`). Result: **zero heap fragmentation, zero per-node `drop_glue` traversal, and strictly bounded transient RSS**.

#### `MetaSlot.flags` and `InferenceArena::freeze` Rejection Boundaries

Bit 0 of `MetaSlot.flags` (`reserved_for_producer`) supports bidirectional type inference by preventing consumer-side coercions or premature fallback defaults from binding a metavariable whose concrete type is still owned by an unelaborated producer expression. Attempting to cross the `freeze` barrier before obligations converge produces structured, pool-safe rejections:

| `freeze` Condition | Returned Error | Pool State Impact |
|---|---|---|
| Reachable `MetaId` has `assigned == u32::MAX` | `Err(InferenceError::Unresolved(meta_id))` | Zero writes to `SemanticPool`; caller defers via waiter or emits ambiguity diagnostic |
| `MetaId` assignment chain forms a cycle (infinite type) | `Err(InferenceError::CyclicMeta(meta_id))` | Detected by iterative expansion's active-visit bitset; zero stack overflow, zero pool pollution |
| `Instantiate` supplies fewer arguments than `Bound` indices in `template` | `Err(InferenceError::BoundOutOfScope { depth, index })` | Hard internal consistency failure caught before interning invalid de Bruijn indices |
| Mutating `var` or unstable path reaches `RuntimeEnv` extraction | `Err(InferenceError::UnstableRuntimeOrigin)` | Rejected prior to `env_shards` interning; diagnostic advises immutable `let` binding |
| Expanded function wraps `PureFunction` around `UnsafeFunction` (or vice versa) | `Err(InferenceError::InvalidFunctionQualifier)` | Enforces §4.1.2 mutual exclusion invariant before touching `term_shards` |

### 6.2 `type_resolution` Migration (`Implementation`, `InherentIndex`, `Capabilities`)

Migrating `compiler/type_resolution/` onto `SemanticPool` handles eliminates the second largest source of heap allocations and cache misses in elaboration:

- **Handleized keys and heads**: Replace every `DeclarationId`, `Term`, and `Vec<String>` inside `implementation::Head` and `implementation::Key` with `DeclId`, `TermId`, and `ExtraSlice` of `SymId`.
- **Static `FrozenImplIndex`**: Owned by `Fcu` (see [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)), indexed by `(TraitDeclId, TypeHeadDiscriminant)` in a read-only static SwissTable whose in-memory layout is isomorphic to its `.flimg` on-disk section. Candidate lookup inspects only matching `(trait, head)` buckets instead of scanning all implementations in the package.
- **Zero-copy `capabilities::World`**: No longer accepts `&[Implementation]`, `&[Trait]`, or `Option<&nir::Package>`. Instead, it borrows a lightweight read-only `(&Fcu, &SemanticPool)` view. This directly eliminates:
  - the **1.24 million `Vec<Term>` clones** previously triggered by `required_trait_world`, and
  - the **11.7% LLC cache-miss hotspot** previously spent inside `sync_nominal_layouts` executing recursive `Term::eq` and `memcmp`.

---

## 7. `ptc`, `layout`, and `type_id` Running Directly on `SemanticPool` + `Fcu` Read-Only Traits

All three downstream semantic engines (`ptc`, `layout`, `type_id`) are completely decoupled from `nir::program::Package`. Legacy `PackageLayoutWorld(&nir::Package)`, `PackageTypeIdWorld(&nir::Package)`, and `DeclarationTheory::from_package_metered(&nir::Package)` are deleted and replaced by narrow read-only traits implemented directly by `&mut PerThread<'fcu>` (and lightweight standalone test stubs).

Because `&mut PerThread<'fcu>` implements all three traits, every metadata query automatically:
1. triggers on-demand single-flight header elaboration (e.g., `ensure_nominal_header`), and
2. records fine-grained read edges into the incremental `DepGraph` (see [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)) with zero boilerplate in `ptc`, `layout`, or `type_id`.

### 7.1 `ptc` (Type Proposition Solver) Directly Consuming `TermId`

```rust
/// Replaces legacy `DeclarationTheory::from_package_metered(&nir::Package)`.
/// Implemented by `&mut PerThread<'fcu>` (and read-only test stubs); triggers
/// `ensure_nominal_header` on demand and records fine-grained `DepGraph` edges.
pub trait PtcWorld {
    fn pool(&self) -> &SemanticPool;
    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;
    fn normal_form_role(&mut self, decl: DeclId) -> Option<NormalFormRole>;
    fn struct_fields(&mut self, decl: DeclId) -> Option<StructFieldSummaryRef<'_>>;
    fn enum_variants(&mut self, decl: DeclId) -> Option<&[SymId]>;
    fn is_sized_nominal(&mut self, decl: DeclId) -> Option<bool>;
    fn is_comptime_only_nominal(&mut self, decl: DeclId) -> Option<bool>;
    fn is_formed_nullary_nominal(&mut self, decl: DeclId) -> bool;
    fn predicate_rule(&mut self, decl: DeclId) -> Option<PredicateRuleRef<'_>>;
}
```

#### Handleized `ptc` Core Data Structures

Every proposition AST node in `ptc` (including `Formula`, `TypePredicate`, and all constraint atoms) shrinks to flat `Copy` handles with zero heap-allocated strings or `Term` subtrees:

| `ptc` Construct | New Handleized Representation | Footprint & Benefit |
|---|---|---|
| `Formula` / `TypePredicate` | Compact handleized trees referencing `TermId` / `DeclId` / `Atom` slots | Zero heap `Term` clones across proposition construction and solving |
| `Atom::Equality` | `Equality(pub TermId, pub TermId)` | 8 bytes, `Copy`; O(1) structural identity check before E-graph union |
| `IntegerTerm` | `IntegerTerm { variable: OptDeclId, offset: i128 }` | 20–24 bytes, `Copy`; zero `String`/`DeclarationId` allocations |
| `SlotSelector` | `Field(SymId) \| Index(u32) \| Variant(SymId)` | 8 bytes, `Copy`; replaces heap-allocated `Arc<str>` |
| `MatchPattern` | `Wild \| Exact(TermId) \| Head(DeclId) \| Tuple(ExtraSlice) \| Or(ExtraSlice)` | Compact Pod enum; sub-patterns stored in unit arena/extra slices |
| `RowLabel` | `Error(TermId) \| Effect { decl: DeclId, args: ExtraSlice }` | Zero `Vec<Term>` per row element |

#### Zero-Clone E-Graph and Reusable `LocalPtcStack`

- **`ptc::Terms` E-graph table**: Legacy `HashMap<Term, usize>` (which deep-copied and recursively hashed every subterm on lookup) is replaced by `FxHashMap<TermId, u32>` (single-instruction 4-byte integer hashing) paired with a dense `nodes: Vec<TermId>`.
- **Eliminating the 8.1% L1i instruction-cache miss hotspot**: Legacy `ptc::Context::clone` and `Drop` traversed deep nested collections on every branch scope. In the new design, `Context` is a lightweight stack of immutable handle frames (`scope` and `assumptions`) housed in `UnitElab`'s reusable `LocalPtcStack`, reusing pre-allocated `Classes` equivalence-class buffers across queries within the same `AnalUnit`.
- **Replayable `Proof` and `Witness` contracts**: Instead of cloning all seven `BTreeMap` / `BTreeSet` tables of `ConstructorContracts` for the entire package on every query, each `Proof` / `Witness` records only the minimal list of `(DeclId, DeclFingerprint)` pairs (or `Fcu` version stamp) actually consulted during solving. Independent proof replay and verification semantics remain 100% intact.

### 7.2 `layout` Directly Consuming `TermId` + Shared Cache Keyed by `core: TermId`

```rust
/// Replaces legacy `nir::layout::LayoutWorld` (all methods use `TermId` / `DeclId` / `SymId`, zero `&nir::Package`).
pub trait LayoutWorld {
    fn pool(&self) -> &SemanticPool;
    fn target(&self) -> Option<TargetData>;
    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole>;
    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64>;
    fn field_alignment(&mut self, decl: DeclId, index: u32) -> Option<u64>;
    fn is_c_abi_nominal(&mut self, decl: DeclId) -> bool;
    fn drop_trait(&mut self) -> Option<DeclId>;
    fn nominal_implements_drop(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<bool>, LayoutError>;
    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;
    fn is_template_identity(&mut self, ty: TermId) -> bool;
    fn nominal_layout(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<NominalLayoutIds>, LayoutError>;
    fn nominal_field_index(&mut self, ty: TermId, field: SymId, fuel: &mut usize) -> Result<FieldLookup, LayoutError>;
}
```

#### Layout Decoupling, Caching, and Complexity Reduction

1. **Body layout decoupled from runtime environment ([`runtime-dependent-types.md`](../runtime-dependent-types.md))**:
   - `compute_layout_and_niche(world, core: TermId, fuel)` consumes **only `TypeRef.core`** (unless a specific field explicitly depends on a value-dependent size).
   - Because `Vec<u8, Arena, a1.ref>` and `Vec<u8, Arena, a2.ref>` share the exact same `core: TermId` (`Nominal(Vec, [U8, Arena, Hole(0)])`), they automatically share a single layout entry—confirming the Flurry design invariant that runtime-dependent allocator parameters never add hidden storage overhead to the container body.
2. **Whole-program sharded layout cache**:
   - `Fcu` maintains `layout_cache: ShardedMap<(TermId, TargetId), LayoutWithNiche>`.
   - Each canonical `(core, target)` pair is computed **once** across all threads and reused in **O(1)** by every subsequent elaboration unit, `FnVerify` pass, and codegen unit (CGU).
3. **Eliminating all 6 O(N) package scans**:
   - Every linear scan in legacy `PackageLayoutWorld` (`structs.iter().find`, `normal_forms.iter().any`, `implementations.iter()`, etc.) collapses to **O(1)** dense array indexing (`Fcu.decls[decl_id]`) or O(1) `FrozenImplIndex` lookup.

### 7.3 `type_id` (128-Bit Merkle ABI Digest) Directly Consuming `TypeRef`

```rust
pub trait TypeIdWorld: LayoutWorld {
    fn package_metadata(&self, pkg: PackageId) -> Option<&PackageMetadata>;
    fn declaration_path(&self, decl: DeclId) -> Option<CanonicalPathRef<'_>>;
    fn stable_since_attr(&mut self, decl: DeclId) -> Result<Option<SymId>, TypeIdError>;
    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]>;
    fn concrete_struct_info(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<ConcreteStructInfoIds>, LayoutError>;
    fn concrete_enum_info(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<ConcreteEnumInfoIds>, LayoutError>;
}
```

#### ABI Identity Contract for Runtime-Dependent Types

`compute_type_id(world, ty_ref: TypeRef, fuel) -> Result<NonZeroU128, TypeIdError>` enforces two strict rules preserving Flurry's cross-compilation-unit ABI guarantees:

1. **Strict rejection of non-global runtime dependencies**:
   - The very first check in `compute_type_id` inspects `ty_ref.env == RuntimeEnvId::EMPTY`.
   - If `ty_ref.env` is non-empty (meaning the type carries any `RuntimeAtom::Local`, `Rigid`, `Bound`, or locally-rooted `Field` dependency), `compute_type_id` immediately returns **`Err(TypeIdError::NonGlobalRuntimeOrigin)`**. A type parameterized by a stack-local arena pointer has no globally meaningful ABI identity across compilation units or dynamic boundaries.
2. **Stable Merkle digest for global singletons**:
   - When `ty_ref.env == RuntimeEnvId::EMPTY`, any `RawTag::RuntimeGlobal(origin)` inside `ty_ref.core` mixes `world.global_runtime_origin_digest(origin)` (32-byte canonical SHA-256 of the singleton's package + canonical path + stable identity) directly into the Merkle SHA-256 stream.
   - Consequently, `std.collections.Vec<u8, DefaultAllocator, DefaultAllocator.default>` yields a deterministic, globally stable 128-bit `type_id` across packages and builds.
3. **Memoized cache**:
   - Once computed, the resulting `NonZeroU128` is stored in `Fcu.type_id_cache: ShardedMap<(TermId, TargetId), NonZeroU128>` (keyed by `core: TermId` since `env == EMPTY` is already verified), eliminating redundant SHA-256 hashing and recursive graph traversals over identical composite types.

#### Acceptance vs. Rejection Boundary Illustration

```flurry
fn query_abi_identities() -> !std.mem.AllocErr void {
    -- Accepted: `DefaultAllocator.default` is a `RuntimeGlobal` singleton;
    -- `TypeRef.env` is empty (`RuntimeEnvId.EMPTY`), yielding a stable 128-bit `type_id`.
    let stable_id = comptime meta.type_id(
        std.collections.Vec<u8, .A = std.mem.DefaultAllocator, .allocator = std.mem.DefaultAllocator.default>
    );

    let local_arena = Arena.new()!;
    -- Rejected with non-global runtime origin error:
    -- `TypeRef.env` contains a local runtime atom for `(query_abi_identities, slot_local_arena)`,
    -- which has no cross-unit global ABI identity.
    -- let invalid_id = comptime meta.type_id(
    --     std.collections.Vec<u8, .A = Arena, .allocator = local_arena.ref>
    -- );
}
```

### 7.4 End-to-End Lifecycle Walkthrough: From `InferenceArena` to `PtcWorld`, `LayoutWorld`, and `TypeIdWorld`

To illustrate how all layers of `SemanticPool` cooperate without ever constructing `nir::program::Package`, trace a single expression `v.push(42)!` inside `UnitElab<'pt>` where `v: std.collections.Vec<u8, .A = Arena, .allocator = a1.ref>`:

```text
Phase 1 — Ephemeral Inference (`UnitElab` + `InferenceArena<'bump>`, 0 global locks):
  1. Allocate fresh `MetaId(0)` for element type `T`, `MetaId(1)` for allocator type `A`,
     and `MetaId(2)` for `quote .allocator`.
  2. Receiver unification binds:
       MetaId(0) := Frozen(TypeRef::from_closed(TermId::U8))
       MetaId(1) := Frozen(TypeRef::from_closed(NominalNullary(Arena)))
       MetaId(2) := Frozen(TypeRef { core: Hole(0, Runtime), env: [Local(fn_cur, slot_a1)] })
  3. Candidate solving probes `impl std.mem.Allocator for Arena` via `Fcu.frozen_impl_index`
     (O(1) static SwissTable lookup) inside `infer.checkpoint()` / commit (0 bytes cloned).

Phase 2 — Single-Pass Freezing Barrier (`infer.freeze` → `SemanticPool`):
  4. `infer.freeze(pool, tid, return_ty_infer)` expands `Instantiate { template: VecPushRet, ... }`:
       - Comptime-evaluates `DecideAllocErr(Hole(0))` → `[AllocErr]` (since `Hole(0) != RuntimeGlobal(DEFAULT_ALLOC)`).
       - Interns `ErrorResult { errors: [NominalNullary(AllocErr)], result: TermId::VOID }`.
       - Returns frozen `TypeRef { core: TermId(Err(AllocErr, Void)), env: RuntimeEnvId::EMPTY }`.
  5. Alpha-canonicalizes `OpenInstanceKey` for `Vec.push` with `(U8, Arena, Hole(0))`,
     hitting `Fcu.open_instance_table` in O(1) (>90% hit rate across all Arena callers).

Phase 3 — Read-Only Downstream Queries (`&mut PerThread<'fcu>` implementing Worlds):
  6. `PtcWorld`: checks any dependent refinement/type-equality obligation via `FxHashMap<TermId, u32>`
     on `LocalPtcStack`, recording `(DeclId(Vec), fingerprint)` in `DepGraph`.
  7. `LayoutWorld`: `compute_layout_and_niche(world, v.ty.core, fuel)` hits `Fcu.layout_cache`
     on `(TermId(Nominal(Vec, [U8, Arena, Hole(0)])), target)` in O(1)—shared across all arenas!
  8. `TypeIdWorld`: if user code asks for `meta.type_id(v.ty)`, rejects immediately on
     `v.ty.env != RuntimeEnvId::EMPTY` with `Err(TypeIdError::NonGlobalRuntimeOrigin)`.

Phase 4 — O(1) Cleanup:
  9. `UnitElab` finishes the function, publishes frozen `BodyIr` + `FnVerificationSummary`,
     and calls `bump.reset()` — releasing 100% of inference temporaries with zero `Drop` traversal.
```

---

## 8. Exact Memory and CPU Budget Analysis (`complex/flurry` Benchmark)

All byte counts below target **x86-64 Linux** and include allocator metadata, shard load-factor slack (`62.5%`), and cold hash columns—no hidden overhead is omitted.

### 8.1 Per-`Term` Footprint Comparison (x86-64 Linux)

| Type / Scenario | Legacy `nir::Term` (owned independently at every occurrence) | New `SemanticPool` (interned once globally + per-reference handle) | Compression Ratio |
|---|---|---|---|
| Primitive types (`u8`, `i32`, `usize`, `bool`, `str`) | 48–56 B / reference | **0 B interned (pre-interned `0..64`) + 4 B `TermId` / 8 B `TypeRef`** | **7x – 14x** |
| Unary wrappers (`*u8`, `?usize`, `lift *A`) | 112–120 B / reference (includes 64B `Box` chunk) | **29 B once globally** (13B SoA + 0B extra + 16B shard) + 4/8 B reference | **15x – 30x** |
| Nullary nominals (`Layout`, `AllocErr`, `SystemAllocator`) | 48–56 B / reference | **29 B once globally** (`NominalNullary`, zero extra) + 4/8 B reference | **7x – 14x** |
| `Vec<u8, DefaultAllocator, DefaultAllocator.default>` | **~280 B / reference** (outer node + `Vec` buf + 3 children) | **49 B once globally** (13B SoA + 20B extra + 16B shard) + 8 B `TypeRef` | **~35x** |
| `Vec<u8, Arena, arena.ref>` (across 50 call sites) | `50 × ~280 B = 14,000 B` (plus 50 open-fn re-elaborations) | **49 B core once** + `50 × 28 B` env + `50 × 8 B` `TypeRef` = **1,849 B** (plus only **1** open-fn elaboration!) | **~7.6x memory + >10x CPU** |
| Weighted mean across all unique `TermId`s (35% zero-extra / 45% small composite / 20% large composite) | ~140 B / node (undeduplicated, full-tree cloned) | **~44 B / unique `TermId`** (includes cold 8B hash + 62.5%-load shard table) | **~30x – 60x (including deduplication)** |

#### Byte-by-Byte Derivation of Pool Constants

- **SoA columns per `TermId` = 13 B**: `1 B` (`RawTag` in `tags`) + `4 B` (`u32` in `data`) + `8 B` (cold `u64` in `hashes`).
- **Shard slot overhead per `TermId` ≈ 16 B**: Each `ShardEntry` is `8 B` (`hash_hi: u32` + `value: AtomicU32`). At typical steady-state load factor `~50%–62.5%`, live table footprint is `~12.8–16 B` per unique `TermId`.
- **Zero-extra term total = 29 B**: `13 B (SoA) + 0 B (extra) + 16 B (shard)`.
- **`Vec<u8, DefaultAllocator, DefaultAllocator.default>` = 49 B**: `13 B (SoA) + 20 B (extra: 5 × u32 = [Decl(Vec), 3, U8, DefaultAllocator, DefaultAllocator.default]) + 16 B (shard)`.
- **Weighted average = ~44 B / unique `TermId`**:
  - 35% zero-extra terms × `29 B` = `10.15 B`
  - 45% small composites (average 3 extra words = 12 B) × `41 B` = `18.45 B`
  - 20% large composites (average 12 extra words = 48 B) × `77 B` = `15.40 B`
  - Sum = **`44.0 B` / unique `TermId`**.

### 8.2 Full Compilation RSS Budget for `complex/flurry` (6 Built-in Sysroot Packages + `json_kit` + `complex/flurry`)

| Memory Component | Estimated Cardinality | Budgeted RSS | Notes |
|---|---:|---:|---|
| `SemanticPool` Term SoA + Extra + Shards (live + retired tables) | 200,000 unique `TermId`s (cap 250K) | **12.8 MB** (cap 16 MB) | `200K × 44 B ≈ 8.8 MB` + retired shard tables `<= 4 MB` |
| `SymPool` (identifiers, field names, string/symbol literals) | 50,000 unique strings | **2.5 MB** | 64 KiB byte chunks + 64-way shard table |
| `RuntimeEnvPool` (non-empty runtime dependency substitutions) | 15,000 unique non-empty envs | **0.5 MB** | 95%+ of types use `RuntimeEnvId::EMPTY (0)` |
| `ComptimeMemoPool` (cross-thread pure comptime memoization) | 30,000 call entries | **1.0 MB** | Replaces 50,293 legacy `prepare_required_root` evaluations |
| `PoolLocal` chunk directories & `MountedImage` remap tables | 16 threads × 64 KiB + 7 package import tables | **1.2 MB** | Zero-copy upstream `.flimg` files reside in OS page cache |
| Concurrent `UnitElab` transient `BumpArena` + `InferenceArena` + `LocalPtcStack` | 16 worker threads × ~1.5 MB peak | **24.0 MB** (transient, reset per unit) | Strictly capped by worker count; does **not** grow with package size |
| **Total `SemanticPool` + Inference Layer Peak RSS** | — | **~42 MB** | **8.4%** of the `<= 500 MB` whole-compiler target (down from `>3 GB` in legacy `Term`/cloning) |

Notice the scaling profile: persistent semantic storage grows linearly only with **unique** semantic types (~18 MB for the entire sysroot + `json_kit` + `complex/flurry`), while the largest allocation (~24 MB) is strictly bounded by `num_workers × ~1.5 MB` and immediately reused via `BumpArena::reset()` after every `AnalUnit`.

#### Workspace Scaling Projection Across Three Codebase Sizes (16 Worker Threads)

| Workspace Scale | Unique `TermId`s | Persistent Pool RSS (`Term` + `Sym` + `Env` + `Memo` + Directories) | Transient `UnitElab` RSS (16 Workers) | Combined `SemanticPool` + Inference RSS |
|---|---:|---:|---:|---:|
| Small library (sysroot mounted + 25K local terms) | 25,000 | ~3.6 MB | ~24.0 MB | **~27.6 MB** |
| `complex/flurry` benchmark (6 sysroot + `json_kit` + app) | 200,000 | ~18.0 MB | ~24.0 MB | **~42.0 MB** |
| Large monorepo (10x `complex/flurry`, 2M unique terms) | 2,000,000 | ~138.0 MB | ~24.0 MB | **~162.0 MB** |

Even at **10x** the scale of `complex/flurry` (2 million distinct interned semantic terms), the entire persistent + transient semantic kernel remains under **165 MB**—less than one-fiftieth of the legacy compiler's `8.06 GB` footprint on `complex/flurry` alone—while remaining 100x below the `2³¹` (`2.14 billion`) capacity of the `1+31` virtual address space.

### 8.3 Quantified CPU Savings (Against Measured Hotspots in the 2026-12-05 Elaboration Profiling Baseline)

1. **Elimination of `Term::clone` / `drop_glue::<Term>` / `malloc` tax (~20% of total CPU cycles)**:
   - `TermId` (4 B) and `TypeRef` (8 B) are `Copy` with trivial no-op `Drop`.
   - `UnitElab` frees all inference and temporary state in O(1) via `BumpArena::reset()`, removing per-node `Drop` traversals and global glibc arena lock contention—cutting kernel `sys` page-fault overhead from **`516 ms` down to `< 30 ms`**.
2. **Elimination of recursive `Term::eq` / `memcmp` (~10.4% of cold-path LLC misses)**:
   - `TermId == TermId` and `TypeRef == TypeRef` collapse to single 32-bit and 64-bit integer register comparisons, completely removing pointer-chasing structural traversals from hot maps and equality checks.
3. **Elimination of `ptc::Context` cloning and `Drop` thrashing (~8.1% of L1i instruction-cache misses)**:
   - Replacing `HashMap<Term, usize>` with `FxHashMap<TermId, u32>` and reusing `LocalPtcStack` / `Classes` eliminates repeated tree copies and recursive destructor instantiations.
4. **Elimination of the 98% open-function cache miss rate**:
   - Canonical `OpenInstanceKey` lifts cache hit rate for `Vec` / `String` / `JsonDoc` methods from **~2% to >90%**. Combined with the single-flight parallel query engine ([`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)), this removes the heaviest repeated elaboration bottleneck in `complex/flurry`.
5. **Elimination of upstream hot deserialization tax**:
   - Zero-copy `.flimg` `mmap` mounting plus on-demand static SwissTable probing allows single-leaf dirty incremental builds to bypass upstream `Term` reconstruction entirely, directly enabling the **`<= 150 ms`** incremental latency target.

---

## 9. Cross-Document Interface Alignment Checklist (For Direct Reference by `02` / `03` / `04`)

To guarantee zero interface drift across all four FCU architecture specifications, this specification freezes the following public types, memory layouts, and invariants for downstream consumers:

| Public Type / Interface | Frozen Layout / Signature | Primary Consumers |
|---|---|---|
| `TermId(u32)`, `OptTermId(u32)` | `#[repr(transparent)]`, `1+31` paged virtual address space (`0..64` pre-interned, `64..2^31` local 16K slab, `2^31..2^32-2` mmap mount; supersedes legacy `[lane:8 \| idx:24]`), `NONE = u32::MAX` | [`02`](02-fcu-and-concurrency.md) (`Fcu`/`DeclSig`), [`03`](03-body-ir-and-comptime.md) (`BodyIr`/VM), [`04`](04-downstream-no-package.md) (`FnVerify`/`Iir`/`.flimg`) |
| `SymId(u32)`, `OptSymId(u32)` | `#[repr(transparent)]`, `EMPTY = 0`, `NONE = u32::MAX` | All four specifications (`01`, `02`, `03`, `04`) |
| `RuntimeEnvId(u32)` | `#[repr(transparent)]`, `EMPTY = 0` | [`02`](02-fcu-and-concurrency.md) (`OpenInstance`), [`03`](03-body-ir-and-comptime.md) (`BodyIr` calls/exprs), [`04`](04-downstream-no-package.md) (`Iir` env delivery) |
| `DeclId(u32)`, `OptDeclId(u32)` | `#[repr(transparent)]`, dense runtime ID / on-disk `1+31` position-independent handle, `NONE = u32::MAX` | [`02`](02-fcu-and-concurrency.md) (`DenseDeclTable`), [`03`](03-body-ir-and-comptime.md) (`BodyIr`/VM), [`04`](04-downstream-no-package.md) (`FnVerify`/CGU/`.flimg`) |
| `GlobalRuntimeId(u32)` | `#[repr(transparent)]`, canonical global runtime singleton (e.g., `DefaultAllocator.default`) | [`02`](02-fcu-and-concurrency.md) (`Fcu`), [`03`](03-body-ir-and-comptime.md) (VM/`BodyIr`), [`04`](04-downstream-no-package.md) (`type_id`/`Iir`) |
| `ExtraSlice` | `#[repr(C)] { start: u32, len: u32 }` (8 B `Copy`; `start == 0` when `len == 0`) | [`02`](02-fcu-and-concurrency.md), [`03`](03-body-ir-and-comptime.md), [`04`](04-downstream-no-package.md) |
| `TypeRef` | `#[repr(C)] { core: TermId, env: RuntimeEnvId }` (8 B `Copy`; equality compares both fields) | [`02`](02-fcu-and-concurrency.md) (`UnitElab`), [`03`](03-body-ir-and-comptime.md) (`BodyIr.tys`), [`04`](04-downstream-no-package.md) (`FnVerify`/`Iir`/`type_id`) |
| `RawTag(u8)` | `#[repr(transparent)]`, active range `0..=71` (all 256 bit patterns valid in Rust; tags `10` and `29` reserved) | `01`, [`04`](04-downstream-no-package.md) (`.flimg` `TermSection`) |
| `OpenInstanceKey` | `#[repr(C)] { owner, decl_inputs, ordinary_inputs, signature, hole_domains }` | [`02`](02-fcu-and-concurrency.md) (`OpenInstanceTable` / `AnalUnit::OpenInstance`) |
| `InferenceArena<'bump>`, `MetaId(u32)`, `InferTermId(u32)` | Per-`UnitElab` local Bump Arena + 8-byte `undo_log` (`LocalUndoLog`), statically barred from entering `SemanticPool` | [`02`](02-fcu-and-concurrency.md) (`UnitElab<'pt>`) |
| `SemanticPool::get_memoized_call` / `put_memoized_call` | `(DeclId, ExtraSlice) -> Option<TermId>` | [`03`](03-body-ir-and-comptime.md) (`ComptimeVm`) |
| `PtcWorld`, `LayoutWorld`, `TypeIdWorld` | `&nir::Package`-free read-only traits over `TermId` / `TypeRef` / `DeclId` / `SymId` | [`02`](02-fcu-and-concurrency.md) (`PerThread`), [`03`](03-body-ir-and-comptime.md) (VM), [`04`](04-downstream-no-package.md) (`FnVerify`/`Iir`) |
| `DiskTermId` / `DiskDeclId` / `DiskSymId` / `DiskRuntimeEnvId` | `1+31` position-independent disk handles + `[64..structural_end)` canonicalized prefix + static `mmap` SwissTable | [`04`](04-downstream-no-package.md) (`.flimg` format and zero-copy loader) |

### Downstream Integration Verification Checklist

Before integrating any consumer in `02`, `03`, or `04` against `SemanticPool`, verify the following non-negotiable invariants:

1. **Zero raw `TermId` equality for runtime-dependent checks**: Never compare `a.core == b.core` as a substitute for full type equality (`a == b` on `TypeRef`); `core` comparison alone is valid only for layout/code-sharing caches where `env` is handled separately.
2. **Zero leakage of ephemeral handles**: Never store `MetaId`, `InferTermId`, or call-site local `RuntimeId` inside `SemanticPool`, `Fcu` tables, `BodyIr`, `Iir`, or `.flimg`.
3. **Zero special-casing of `Tuple` / `meta.List`**: Never branch on declaration names or introduce special `RawTag`s for built-in normal forms; query `normal_form_role(decl)` through `PtcWorld` / `LayoutWorld` exclusively when layout authority is required.
4. **Identical FLIM v8 validation on construct and mount**: Both `SemanticPool::intern_term` and `.flimg` mounting must run the exact same `Function` tail-flag and `collector_bits` validator, rejecting empty bitmaps and out-of-range bit indices.
5. **Deterministic S-expression output**: Diagnostics, snapshots, and golden tests must format handles exclusively via `TermDisplay`, `TypeRefDisplay`, and `RuntimeEnvDisplay`, never printing raw integer IDs, thread indices, or hash values.

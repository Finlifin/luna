# 32. Architecture Patterns and Built-in / `std` Quick-Reference Index

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/32-architecture-patterns-and-stdlib-index.md)

Across Parts 1 through 5, this tutorial built Flurry's mental model layer by layer—from everyday values and native `?T`/`!E T` up to compile-time staging, algebraic effects, formal verification, and heterogeneous compilation targets. This final chapter brings those five layers together into concrete systems-architecture patterns, offers a compact tool-selection matrix, and provides a corpus-grounded quick-reference index to Flurry's six built-in sysroot packages.

## How the Five Layers Compose

Real Flurry codebases do not live exclusively in one layer; they keep everyday hot paths in `L0`–`L2` and bring in `L3`–`L4` precisely where staging, effect isolation, formal contracts, or target projection pay off:

| Layer | Chapters | Core Capabilities | Primary Engineering Payoff |
|---|---|---|---|
| **L0 — Everyday Core** | [01](01-values-bindings-and-expressions.md)–[07](07-modules-packages-and-tests.md) | Value bindings, structs/enums/tuples, postfix `match`/`when`, native `?T` and `!E T`, `Array`/`Slice`/`Vec`/`str`/`String`, modules, named `test` | Concise, predictable control flow with zero wrapper enums |
| **L1 — Memory & Bit Control** | [08](08-affine-values-copy-clone-and-drop.md)–[14](14-working-with-host-io-and-files.md) | `Once`/`Copy`/`Clone`/`Drop`, `.ref`/`.*` sequential aliasing & reachability, `outcomes` Stage 1 (`MemoryView`), purity `P0`–`P5`, `BitVec<N>`, `unsafe`/FFI | Deterministic cleanup, tracked pointer liveness, exact bit/ABI layout |
| **L2 — Generic & Allocator Abstraction** | [15](15-generics-and-where-clauses.md)–[20](20-building-an-allocator-aware-container.md) | `where` generics, `derive`/`trait`/`impl`, specialization, `%c fn` closures & `dyn Trait`, runtime-dependent `quote` allocators (`DecideAllocErr`), `outcomes` Stage 2 | Zero-overhead allocator polymorphism and reusable data structures |
| **L3 — Full-Stack Programmability** | [21](21-compile-time-computation-and-staging.md)–[26](26-frontend-macros-and-metaprogramming-map.md) | `comptime` value-ref staging, normal-form heads, `^attrs.*`, `Type.repr_of` reflection, `derive fn`, two-phase traits, CMTT, frontend macros | Eliminating boilerplate and validating schemas/formats at compile time |
| **L4 — Effects, Verification & Targets** | [27](27-algebraic-effects-and-handlers.md)–[31](31-heterogeneous-pipeline-projection-and-intrinsics.md) | `effect`/`# { ... }`/`.use`, `direct_passing` & `inline effect`, delimited continuations & structured `async effect`, `verified` (`outcomes` Stage 3), pipeline projection & intrinsics | Composable side effects, testable concurrency, machine-checked proofs, and multi-target backends |

## Four Reference Architecture Patterns

### 1. Data-Oriented Systems and Compilers (`L0`–`L3`)

Compilers, query engines, and simulation kernels favor flat contiguous tables and arena-scoped lifetimes over pointer-heavy object graphs:

- Store records in dense `Vec<T, .A = A, .allocator = alloc>` slabs addressed by compact typed indices.
- Accept an optional allocator through `where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default` and return `!std.mem.DecideAllocErr(allocator) T` so default-allocator callers see zero `AllocErr` noise while arena/fixed-buffer callers handle allocation failure explicitly.
- Generate lookup tables and trait implementations with `comptime`, `Type.repr_of`, and `derive`, while keeping hot passes `pure fn` (`P4`) with explicit `outcomes` summaries.

```flurry
use std.prelude.*;

struct NodeTable
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    tags: Vec<u8, .A = A, .allocator = allocator>,
    spans: Vec<u32, .A = A, .allocator = allocator>,
}

impl NodeTable<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn try_push(*self, tag: u8, span: u32) -> !AllocErr usize
    where
        outcomes self.tags.grow_effect(alloc) and self.spans.grow_effect(alloc),
    {
        self.tags.try_reserve(1usize)!;
        self.spans.try_reserve(1usize)!;
        let id = self.tags.len();
        self.tags.try_push(tag)!;
        self.spans.try_push(span)!;
        id
    }

    pub fn push(*self, tag: u8, span: u32) -> !DecideAllocErr(alloc) usize
    where
        outcomes self.tags.grow_effect(alloc) and self.spans.grow_effect(alloc),
    {
        deliver_alloc<alloc>(self.try_push(tag, span))
    }
}
```

### 2. Binary Codecs, Parsers, and Wire Protocols (`L0`–`L2`, `L4`)

Network protocols, file formats, and instruction decoders demand zero-copy slicing and bit-exact layouts:

- Model wire headers with `^attrs.packed.bit` or inspect bit ranges directly via `value'bitvec` and `BitVec<N>` bit-level matching.
- Parse over borrowed `Slice<u8>` views returning native `!ParseErr T`, eliminating errors with `! { ... }` and trailing `catch` only at protocol boundaries.
- Stream decoded records through `inline effect` (mirroring `builtin.Iterator`'s `emit_item`) so producer and consumer fuse into a tight loop with zero intermediate allocations.
- Graduate critical bounds-sensitive decoders from `safe` (runtime `assumes`) to `verified` (`requires`, `ensures`, `decreases`) once the parser contract stabilizes.

### 3. Structured Services and Testable Async Workflows (`L2`, `L4`)

Network services and distributed coordinators combine concurrent I/O with deterministic simulation testing:

- Express time (`std.time.Clock`), structured logging, and external RPCs as `effect enum` operations, and pass read-only per-request context (trace IDs, deadlines, feature flags) through `^attrs.effects.direct_passing`.
- Use `async effect` + `.use(runtime)` for concurrent fan-out so every handler scope automatically drains unawaited child tasks on normal exit and cancels sibling tasks cleanly on `!` error exit.
- Swap production handlers (`with_system_clock`, live async runtime) for deterministic single-threaded test handlers to reproduce timeouts, retries, and fault injection instantaneously without wall-clock sleeps.

```flurry
use std.time.{Clock, Duration}

^attrs.effects.direct_passing
effect request_budget() -> Duration;

enum ServiceErr {
    BackendDown,
}

async effect query_replica(shard: u32) -> !ServiceErr u64;

fn fetch_quorum() -> #[request_budget, Clock, query_replica] !ServiceErr u64 {
    let left = query_replica(0u32)#;
    let right = query_replica(1u32)#;
    let a = left.await!;
    let b = right.await!;
    let _ = request_budget()#;
    a + b
}
```

Here `request_budget` passes read-only config with zero per-read handler dispatch, `query_replica` fans out structured child tasks whose lifecycle is bound to the caller's handler scope, and `ServiceErr` stays on the zero-capture `!E T` return path.

### 4. Reusable Libraries and Heterogeneous Kernels (`L2`–`L4`)

Foundational libraries and accelerator kernels serve both compile-time and runtime callers across multiple targets:

- Pair runtime traits (`Eq`, `Display`, `ConcatPatternView`, `VariadicCollector`) with independent `comptime trait` counterparts (`meta.ComptimeEq`, `meta.ComptimeDisplay`, `ComptimeConcatPatternView`, `ComptimeVariadicCollector`) implemented via `comptime impl` when types participate in both stages.
- Share contracts and fixtures across implementations and tests using `template fn` and `template test`.
- Gate target-specific `^attrs.compilation.intrinsic_enum` wrappers with `inline if build.target.features.get(.feat) matches true?` for compile-time pruning, `^attrs.compilation.target_feature(...)` for runtime CPU dispatch, and `^attrs.compilation.project(...)` for device pipelines.

## Choosing the Right Flurry Tool

| Engineering Need | Preferred Mechanism | Avoid Reaching First For |
|---|---|---|
| Recoverable failure stopping the current call | `!E T`, `expr!`, `expr! { ... }` | Algebraic effects or wrapper enums |
| Read-only ambient config down a call graph | `^attrs.effects.direct_passing` | Global mutable statics or monolithic config structs |
| Swappable I/O, logging, or clocks | Direct `effect` / `effect enum` + `.use(handler)` | Global singletons |
| Zero-overhead push streams / iteration | `inline effect` (`Iterator` / `emit_item`) | Heap-allocated callback queues |
| Generators or custom cooperative schedulers | Capturing `catch k: builtin.Continuation` + `.use(pool)` | Hand-rolled state-machine enums |
| Concurrent subtasks with cancellation | `async effect` + `.await` + `.use(runtime)` | Detached fire-and-forget threads |
| Compile-time validation or code generation | `comptime`, `Type.repr_of`, `derive fn`, CMTT | Frontend syntax macros (reserve for new surface syntax) |
| Stronger proofs on critical kernels | `verified fn` (`requires`/`ensures`/`outcomes`) | Disabling checks or widening `unsafe` |

## Built-in Packages Architecture (Sysroot DAG)

Flurry's standard environment consists of exactly **six** built-in sysroot packages arranged in a strict acyclic dependency order (see [`library/README.md`](../library/README.md) and [`library/STRUCTURE.md`](../library/STRUCTURE.md)):

```text
attrs <- verification <- builtin <- meta <- build <- std
```

- **Default preludes**: `attrs`, `verification`, `builtin`, `meta`, and `build` have their preludes imported automatically into user packages (resolved through ordinary wildcard lookup with declaration-identity deduplication).
- **Explicit `std` prelude**: `std.prelude` is **never** imported implicitly—import it with `use std.prelude.*;` in host-targeting code.
- **No `Option` or `Result` enums**: Optionality (`?T`, `null`, `x?`) and error results (`!E T`, `error e`, `x!`, `! { ... }`) are native language types with helper protocols in `builtin`, not standard-library wrapper enums.

## Built-in Packages & `std` Quick-Reference Index

### Core Sysroot Packages (`attrs`, `verification`, `builtin`, `meta`, `build`)

| Package | Default Prelude | Key Public Modules & Symbols | Source Entry |
|---|---|---|---|
| **`attrs`** | Yes | `abi(.c \| .system \| ...)`, `comptime_phase`, `metadata`, `stable_since`; `attrs.packed.{byte, bit}`, `attrs.layout.align`, `attrs.mem.volatile`, `attrs.purity.{p0..p5, value_receiver}`, `attrs.effects.{direct_passing, stack_strategy}`, `attrs.compilation.{intrinsic_enum, pipeline, project, target_feature, inline_always, inline_never, cold}`, `attrs.pipeline.*`, `attrs.codegen.{max_frame, naked}`, `attrs.derivation.default`, `attrs.macros.*`, `attrs.quote_fn_template.*` | [`library/attrs/README.md`](../library/attrs/README.md) |
| **`verification`** | Yes | `MemoryView`, `MemoryEffect`, `AsCell`, `read`, `write`, `kill`, `move`, `connect`, `system`, `modify`, `empty_effect`, `empty_view`, `union_view`, `sub_view`, `separated`, `reach_subset`, `reach_static`, `repeatable`, `nonescaping_args`, `ptr_from_addr`, `spec_ptr_cast` | [`library/verification/README.md`](../library/verification/README.md) |
| **`builtin`** | Yes | Primitives (`bool`, `char`, `u8`–`u128`/`i8`–`i128`/`usize`/`isize`, `f16`/`bf16`/`f32`/`f64`, `Integer`, `Float`, `str`, `BitVec<N>`, `Array<T, N>`, `Slice<T>`, `Tuple<...Es>`), `OptionalOps`/`ErrorResultOps`, `Once`/`Linear`/`Clone`/`Copy`/`Drop`, `Eq`/`Ord`/`Hash`/`Default`, `Iterator`/`emit_item`/`StepIterator`, `HandleEffect`/`HandleCapturingEffect`/`HandleError`/`Await`/`AsyncRuntime`/`AsyncHandle`, `builtin.fmt` (`Display`/`Debug`/`ByteWriter`), `builtin.text`, `builtin.math`, `builtin.atomics`, `builtin.control`, `builtin.mem` | [`library/builtin/README.md`](../library/builtin/README.md) |
| **`meta`** | Yes | `meta.List<T>`, `meta.Object`, `meta.Map`/`meta.Set`, `meta.math`, `meta.type_id`, `StructBuilder`/`EnumBuilder`, reflection (`Type.repr_of`, fields/variants), `ComptimeEq`/`ComptimeOrd`/`ComptimeHash`/`ComptimeDisplay`/`ComptimeDebug`, CMTT code types (`ExprCode`, `PatternCode`, `ArmCode`, `CodeContext`), AST & token buffers (`TokenBuffer`, `FlurryExpr`, `Parse`), `meta.compilation` | [`library/meta/lib.fl`](../library/meta/lib.fl) |
| **`build`** | Yes | `build.mode`, `build.target` (`arch`, `os`, `pointer_bits`, `features.get(.feat)` + `is_64_bit`, `has_feature`), `build.package_metadata(alias)` (`features.get(.key, T)`) | [`library/build/README.md`](../library/build/README.md) |

### Host Standard Library (`std` — Explicit `use std.prelude.*;`)

Importing `use std.prelude.*;` brings into scope core allocator primitives (`Allocator`, `DefaultAllocator`, `AllocErr`, `DecideAllocErr`, `deliver_alloc`, `is_default_allocator`), `Box`, `Vec`, `Slice`, `String`, `CowStr`, `Arc`, `Path`/`PathBuf`, `Send`/`Sync`, `IoErr`/`Reader`/`BufRead`/`Write`, `Display`/`Debug`/`ByteWriter`/`FormatErr`, formatting helpers (`format`, `format_into`, `print`, `println`, `eprint`, `eprintln`, `write_fmt`, `comptime_format`), and panic/assertion helpers (`panic`, `assert`, `assert_eq`, `abort`). Specialized facilities live in explicit `std` submodules:

| Module | Key Public Types, Effects, and Functions |
|---|---|
| **`std.mem`** | `AllocErr`, `RawBlock`, `Allocator`, `SystemAllocator`, `DefaultAllocator` (`.default`), `Id`, `is_default_allocator`, `DecideAllocErr`, `deliver_alloc`, `FixedBufferAllocator`, `ArenaAllocator`, `Box<T, .A, .allocator>`, `Layout` |
| **`std.collections`** | `Vec<T, .A, .allocator>`, `VecDeque<T, .A, .allocator>`, `BinaryHeap<T, .A, .allocator>`, `HashMap<K, V, .A, .allocator>`, `HashSet<T, .A, .allocator>`, `Slice` helpers |
| **`std.string`** / **`std.text`** | `String<.A, .allocator>`, `CowStr`, `CompactStr`, UTF-8 helpers (`Utf8Err`, `validate_utf8`, `from_utf8`, `String.from_utf8_lossy`) |
| **`std.fmt`** | Compile-time checked `format`, `format_debug`, `format_into`, `write_fmt`, `comptime_format`, `print`, `println`, `eprint`, `eprintln`, `FormatErr` |
| **`std.io`** | `Reader`, `BufRead`, `Write`, `Seek`, `SeekFrom`, `ByteWriter`, `Stdin`, `Writer`, `Cursor`, `BufReader`, `BufWriter`, `IoErr` |
| **`std.fs`** / **`std.path`** | Affine `File` (`open_str`, `create_str`, `read`, `write`, `Seek`, `Drop`), `read_to_string`, `write_str`, `Path`, `PathBuf`, `AsPath` |
| **`std.env`** / **`std.process`** / **`std.panic`** | `env_var`, `vars`, `args`, `current_dir`, `temp_dir`, `EnvErr`; `Command`, `Child`, `Output`, `ExitCode`, `ExitStatus`, `exit`, `abort`; `panic`, `assert`, `assert_eq`, `set_panic_hook` |
| **`std.ffi`** | `CStr`, `CString<.A, .allocator>`, `with_cstr`, `NulErr`, `FromBytesWithNulErr` |
| **`std.time`** | `Duration`, `Instant`, `SystemTime`, `TimeErr`, `sleep`, algebraic `Clock` effect, `SystemClock`, `with_system_clock` |
| **`std.sync`** / **`std.thread`** | `Send`, `Sync`, `Arc`, `Mutex`, `RwLock`, `Condvar`, `OnceLock`, `LazyLock`, `Barrier`, `Semaphore`, channels (`mpsc`, `mpmc`, `oneshot`, `broadcast`), `spawn`, `scope`, `Thread` |
| **`std.runtime`** | `TypedContinuation<Y, B>`, `StackPool`, `StackSlot`, `StackPoolErr`, `BoundedStackPool`, `GuardedStackPool`, `bounded_stack_bytes_for`, `verify_bounded_stack_bytes`, `require_bounded_stack_bytes` (`Await`, `AsyncRuntime`, and `AsyncHandle` live in `builtin`) |
| **`std.net`** | `IpAddr`, `Ipv4Addr`, `Ipv6Addr`, `SocketAddr`, `TcpListener`, `TcpStream`, `UdpSocket`, `UnixListener`, `UnixStream`, `NetErr`, `AddrParseErr` |
| **`std.asm`** / **`std.simd`** / **`std.os`** | `std.asm.X86`, `std.asm.AArch64` intrinsic enums; SIMD helpers; `std.os.fd`, `std.os.linux`, `std.os.unix` platform wrappers |

### Everyday API Quick Reminders

- **Type & reflection queries**: `Type.size_of(T)`, `Type.align_of(T)`, `Type.repr_of(T)`, and `meta.type_id(T)`.
- **Arrays & slices**: `Array<T, N>.from_repeat(val)` for constant-filled fixed arrays; `Slice<T>` for borrowed contiguous views.
- **Allocator-parametric APIs**: default handle `std.mem.DefaultAllocator.default`, identity `std.mem.Id<alloc>`, conditional error row `std.mem.DecideAllocErr(alloc)`, and result adapter `std.mem.deliver_alloc<alloc>(res)`.
- **Naming conventions**: dot-separated paths everywhere (no `::`), error types in `PascalCase` ending with `Err` (`IoErr`, `AllocErr`, `Utf8Err`, `ParseErr`) with `PascalCase` variants, and ordinary enum variants in `snake_case`.

## Key Takeaways

- Compose Flurry's five layers pragmatically: keep hot paths in `L0`–`L2` (values, pointers, `outcomes`, `quote` allocators), use `L3` (`comptime`, reflection, `derive fn`) to remove structural boilerplate, and reserve `L4` (effects, `verified`, pipeline projection) for explicit capability boundaries, formal guarantees, and multi-target backends.
- Respect the strict sysroot DAG (`attrs <- verification <- builtin <- meta <- build <- std`): five preludes are auto-imported, while `std.prelude` is always imported explicitly with `use std.prelude.*;`.
- Reach for native `?T` and `!E T` before algebraic effects, `^attrs.effects.direct_passing` for nullary ambient context, `inline effect` for fused push streams, and `async effect` + `.use(runtime)` for structured concurrency.

## Where to Go Next

- For complete formal rules, edge cases, and compiler contracts, browse the authoritative specification under [`docs/README.md`](../docs/README.md) and the surface grammar in [`docs/grammar/syntax`](../docs/grammar/syntax).
- For concrete idiomatic Flurry implementations of every built-in protocol, allocator container, and effect handler, inspect the live sysroot sources under [`library/README.md`](../library/README.md).

---

**Navigation:** [← 31. Heterogeneous Pipeline Projection and Intrinsics](31-heterogeneous-pipeline-projection-and-intrinsics.md) · [Tutorial Index](README.md)

**Further Reading:** [Built-in Packages Specification](../docs/code-organization/builtin-packages.md) · [Sysroot Overview](../library/README.md) · [Six-Package Source Layout](../library/STRUCTURE.md) · [`std` Reference](../library/std/README.md)

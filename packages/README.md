# Flurry infrastructure packages

The `flurry-infra` umbrella groups Tier 3 libraries built on `library/` (Tier 1)
and `ecosystem/` (Tier 2). Its [manifest](package.fl) lists every member.

[Copper TUI](copper_tui) provides Linux x86-64 terminal applications with
Silver-style declarative components, pooled controllers and a cell renderer.
The [Lava editor](../demos/copper) uses the same packages and optional
[embedded terminal](copper_pty).

## Quick Start

```sh
# Run all packages natively with lockfile verification (auto-discovers sysroot)
./target/release/luna test packages --workspace --locked

# Run a single member package
./target/release/luna test packages -p regex_engine

# Inspect the resolved workspace dependency tree
./target/release/luna tree packages --workspace

# Regenerate or verify deterministic SHA-256 lockfile
./target/release/luna lock packages
./target/release/luna lock packages --check

# Emit machine-readable workspace metadata JSON
./target/release/luna metadata packages --format json
```

The workspace covers every top-level package. The standalone applications
under `examples/` and rejection fixtures under `tests/` have their own
manifests. Run them separately using the instructions in each parent package.
The `uring_rt` and `web_kit` tests need local loopback sockets.

The full native test run includes `llvm_kit`. Its tests load `libLLVM.so`
through the system loader and require the LLVM-C interface and x86 target
symbols described in the [LLVM setup guide](llvm_kit/README.md).

## Flurry Language Sweet Spots Showcased

- **Runtime-dependent Allocator paradigm & Zero-`AllocErr`**: containers and parsers declare `where use std.mem.alloc_params` and bind an existing allocator with `where use std.mem.alloc_binding`, use `DecideAllocErr`/`deliver_alloc`, and are natively verified with `DefaultAllocator`, `ArenaAllocator`, and `FixedBufferAllocator`.
- **Native `?T` optionals & open error rows**: `!E T`, `![E1, E2] T`, `!` propagation, `! { ... }` elimination, `PascalCase` `*Err` enums & variants vs. `snake_case` ordinary enum variants.
- **Two-graph memory views & `&r T` reachability**: `AsCell`, `spec fn` views, and zero-copy `&input` / `&self.buffer()` slices across parsers, regex captures, URI views, and containers.
- **Multi-trait `derive`**, named default parameters (`.indent = 2`, `.delimiter = 44`, `.context = 3`), **`pure comptime fn`** lookup tables, **`BitVec<N>`** bit algebra, **affine `Drop`** (e.g. volatile key zeroization), and **algebraic effects** (`effect Random`, `effect on_evict`, `effect on_row`, `effect emit_diagnostic`, `WireLog`/`WireTrace`/`WireMetric`).

## Compiler building blocks

| Package | Direct dependencies | Use |
|---|---|---|
| [index_vec](index_vec/README.md) | `std` | Typed dense IDs, ranges, borrowed slices and side tables |
| [arena_kit](arena_kit/README.md) | `std` | Stable chunks, string slabs, rollback and frozen access |
| [intern_kit](intern_kit/README.md) | `std`, `index_vec` | Intern strings, values and ordered DAGs, including concurrent publication |
| [source_map](source_map/README.md) | `std` | Source snapshots, line indexing and byte, scalar, UTF-16 and display coordinates |
| [diagnostic](diagnostic/README.md) | `std`, `source_map` | Ariadne-style multi-file reports with labels, annotations and terminal colors |

Run `luna test tests/bootstrap --sysroot library` for the
[five-package example](../tests/bootstrap/src/lib.fl). It finds the same
name in two Chinese source files and renders a diagnostic using both spans.
[Renderer comparison](diagnostic/README.md#comparison-with-the-rust-renderer)
explains how to compare the output with Ariadne 0.5.1.

### Source text and input files

| Package | Direct dependencies | Use |
|---|---|---|
| [vfs_kit](vfs_kit/README.md) | `std` | Overlay or hide disk files and capture owned snapshots of selected paths |
| [mmap_kit](mmap_kit/README.md) | `std` | Map files and anonymous memory on x86-64 Linux with private or shared writes |
| [rope](rope/README.md) | `std` | Edit UTF-8 text in a balanced tree and translate byte and scalar positions |
| [unicode_kit](unicode_kit/README.md) | `std`, `ecosystem/unicode_protocol`, `source_map` | Check Unicode 16 identifiers, normalize text and measure widths with Unicode 15.1 data |
| [automata](automata/README.md) | `std` | Simulate epsilon-NFAs and build minimized DFA tables over Unicode scalar ranges |
| [pretty_print](pretty_print/README.md) | `std`, `unicode_kit` | Lay out document groups and S-expressions at a target display width |

### Exact arithmetic and constant evaluation

| Package | Direct dependencies | Use |
|---|---|---|
| [num_big](num_big/README.md) | `std`, `ecosystem/numerics` | Compute with arbitrary-precision natural numbers, signed integers and reduced rationals |
| [apint](apint/README.md) | `std`, `num_big` | Evaluate fixed-width integer operations, shifts and overflow at arbitrary bit widths |
| [apfloat](apfloat/README.md) | `std`, `num_big` | Round exact arithmetic to binary floating-point formats and inspect exception flags |

### Collections and state management

| Package | Direct dependencies | Use |
|---|---|---|
| [ordered_map](ordered_map/README.md) | `std` | Preserve insertion order in hash maps and sets with dense indexed access |
| [persistent_collections](persistent_collections/README.md) | `std` | Branch sorted maps, sets and vectors while sharing unchanged pages of `Copy` elements |
| [rollback_kit](rollback_kit/README.md) | `std` | Undo nested edits to vectors and maps or restore shadowed names on scope exit |
| [union_find](union_find/README.md) | `std`, `rollback_kit` | Merge disjoint sets, check additive constraints or roll back speculative unions |
| [incremental](incremental/README.md) | `std`, `intern_kit` | Cache dynamic queries, invalidate dependent results and recover from cycles |
| [parallel_kit](parallel_kit/README.md) | `std` | Run task groups on reusable POSIX workers with work stealing and cooperative cancellation |

### Control flow and register allocation

| Package | Direct dependencies | Use |
|---|---|---|
| [graph_kit](graph_kit/README.md) | `std`, `ecosystem/collections_ext` | Analyze compressed graph snapshots for components, dominance, natural loops and coloring |
| [dataflow](dataflow/README.md) | `std`, `graph_kit` | Solve forward and backward dataflow problems with a reusable worklist |
| [mml](mml/README.md) | `std` | Author comptime Matching mu-Logic derivations and replay standalone fixed-point certificates |
| [regalloc](regalloc/README.md) | `std`, `index_vec` | Allocate a single register class by linear scan and plan spill loads and stores |

### Binary formats and code generation

| Package | Direct dependencies | Use |
|---|---|---|
| [binary_kit](binary_kit/README.md) | `std` | Read and write byte streams in either byte order and pack bits least significant first |
| [hardware_kit](hardware_kit/README.md) | `std` | Query X86 and AArch64 processor defaults, check ISA profiles and estimate instruction costs |
| [target_kit](target_kit/README.md) | `std`, `binary_kit` | Parse target triples and feature overrides and determine pointer layout and object format |
| [object_kit](object_kit/README.md) | `std`, `binary_kit` | Inspect sections, symbols and relocations in ELF64, COFF and 64-bit Mach-O object files |
| [archive_kit](archive_kit/README.md) | `std`, `binary_kit` | Read GNU ar members and write deterministic static libraries with a 32-bit symbol index |
| [dwarf_kit](dwarf_kit/README.md) | `std`, `binary_kit`, `codec_base` | Write DWARF 4 compilation units, scalar type descriptions and line programs |
| [machine_code](machine_code/README.md) | `std`, `binary_kit` | Assemble and decode a subset of x86-64 integer instructions and patch relative displacements |
| [dynlib](dynlib/README.md) | `std` | Own POSIX library handles and look up required or optional function symbols |
| [llvm_kit](llvm_kit/README.md) | `std`, `dynlib` | Load LLVM-C, build and verify single-block integer functions and emit x86 objects |

### Testing

| Package | Direct dependencies | Use |
|---|---|---|
| [property_test](property_test/README.md) | `std`, `ecosystem/testing`, `ecosystem/random`, `prng` | Replay seeded tests, shrink failing values and minimize state-machine traces |
| [snapshot_test](snapshot_test/README.md) | `std`, `diff_kit` | Compare text snapshots and fixture directories, normalize line endings and generate unified patches |

## Other selected packages

### 1. High-Performance Data Structures (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `slot_map` | `std` | 64-bit `BitVec`-packed ABA-safe generational `SlotMap` + dense ECS `SecondaryMap` + `AsCell` views |
| [`ecs_core`](ecs_core/README.md) | `slot_map`, `std` | Generational entities, typed component stores and live joins |
| `ecs_grid` | `std` | Checked 3D cell indexing, face neighbors and open terrain movement |
| `ecs_time` | `std` | Fixed simulation ticks with bounded catch-up and retained backlog |
| [`ecs_snapshot`](ecs_snapshot/README.md) | `binary_kit`, `hash_kit`, `std` | Versioned save frames with CRC32C and tick-ordered input replay |
| `ecs_jobs` | `ecs_core`, `std` | Priority jobs with exclusive targets, generational cancellation and worker reassignment |
| `ecs_path` | `ecs_grid`, `std` | Reusable reverse BFS for unit-cost terrain and directed stairs, with O(1) next-step queries |
| `ecs_events` | `std` | Single-consumer FIFO with explicit publication and retained unread events |
| `ecs_schedule` | `ecs_events`, `std` | Serial systems grouped by 64-bit access masks, with a deferred command barrier |
| `btree` | `std` | Configurable-order cache-friendly `BTreeMap` & `BTreeSet` with split/borrow/merge & invariant checker |
| `lru_cache` | `std` | O(1) intrusive-index `LruCache` + SOSP-2023 `S3FifoCache` + algebraic `effect on_evict` |
| `bitset` | `std` | 64-bit word-packed `BitSet` (hardware `popcnt`/`ctz`/`clz`, `rank`/`select`, `BitVec` slices) + sparse `RunBitmap` |
| `bloom_filter` | `std`, `bitset` | Kirsch-Mitzenmacher double-hashing `BloomFilter` + 64-bit `HyperLogLog++` cardinality estimator |

### 2. Cryptography, Hashing, PRNG & Distributed IDs (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `hash_kit` | `std` | xxHash64, FNV-1a 64, Murmur3-32, comptime-table CRC32 IEEE & CRC32C Castagnoli, Adler-32 |
| `crypto_hash` | `std` | SHA-256, SHA-512, full Merkle-tree BLAKE3 (+ XOF), HMAC-SHA256, HKDF-SHA256, `ct_eq` |
| `aead_cipher` | `std`, `crypto_hash` | RFC 8439 ChaCha20, 5×26-bit GF(2¹³⁰−5) Poly1305, ChaCha20-Poly1305, XChaCha20-Poly1305, zeroize-on-drop `SecretKey` |
| `prng` | `std` | SplitMix64, PCG32, Xoshiro256++, ChaCha20-DRBG, Lemire bounded ints, Box-Muller Gaussian, Fisher-Yates, `effect Random` |
| `id_gen` | `std`, `prng` | RFC 9562 UUID v4 & v7, Crockford Base32 monotonic ULID, 64-bit Snowflake |

### 3. Data Formats, Wire Encodings & Compression
| Package | Dependencies | Highlights |
|---|---|---|
| `codec_base` | `std`, `ecosystem/encoding` | RFC 4648 Base64 (Std/URL), Base32 (Std/Crockford), Hex, RFC 3986 Percent, ULEB128/SLEB128/ZigZag; implements `WireEncode` |
| `json_kit` | `std`, `ecosystem/serialization` | RFC 8259 DOM + UTF-16 surrogate pairs, zero-copy `JsonScanner`, RFC 6901 JSON Pointer, pretty emitter; implements `Serialize<.json>`/`Deserialize<.json>` |
| [`yaml_kit`](yaml_kit/README.md) | `std`, `ecosystem/serialization`, `ecosystem/config` | Parse YAML documents, replay events, emit block YAML and load typed configuration |
| `toml_cfg` | `std`, `ecosystem/config` | TOML v1.0 parser (tables, `[[array]]`, inline tables, multiline strings), `LayeredConfig` deep merge; implements `ConfigLoad<.toml>` |
| `csv_kit` | `std`, `ecosystem/serialization` | RFC 4180 CSV/TSV cursor & writer with named defaults, algebraic `effect on_row`/`on_field`; implements `Serialize<.csv>`/`Deserialize<.csv>` |
| `lz_compress` | `std`, `ecosystem/compression` | LZ4 Block hash-table codec, LZSS sliding-window, PackBits RLE, Delta+ZigZag+Varint; implements `Compress`/`Decompress`/`BoundedCompress` |

### 4. Text, Regex, Glob, Diff, SemVer & Parsers (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `regex_engine` | `std` | O(n·m) ReDoS-immune Thompson NFA + iterative PikeVM, 256-bit `'bitvec` classes, captures (`&text`), replace, split |
| `glob_match` | `std` | O(n·m) DP glob/globstar (`**`) + nested `{a,{b,c}}` braces + `.gitignore` `RuleSet` + zero-copy POSIX path toolkit |
| `diff_kit` | `std` | Eugene Myers O(ND) shortest edit script, Unified Diff + lossless `apply_patch`, Levenshtein, Damerau-Levenshtein, Jaro-Winkler, LCS |
| `semver_kit` | `std` | Strict SemVer 2.0 (`VersionRef` + owned `Version`), full `VersionReq` (`^`/`~`/`,`/`||`), `resolve_best` & conflict diagnostics |
| `expr_parser` | `std` | Zero-copy `SourceCursor` (`AsCell`/`Checkpoint`), generic `PrattTable`, constant-folding AST arena, `effect emit_diagnostic` recovery |

### 5. Web/HTTP, Calendar, CLI, Numerics/FFT & Observability (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `http_wire` | `std`, `ecosystem/wire` | Zero-copy RFC 3986 URI (`UriView`), HTTP/1.1 request/response parser & serializer, RFC 9112 chunked codec (`Codec<.http1_chunked>`) |
| `chrono_kit` | `std`, `ecosystem/datetime` | O(1) Howard Hinnant Gregorian calendar (`Calendar<.gregorian>` + `ComptimeCalendar`), ISO week, RFC 3339 / ISO-8601 (`DateTimeFormat`), `FixedTimeZone` |
| `cli_kit` | `std`, `ecosystem/cli` | Declarative POSIX/GNU flag/subcommand parser, clustered switches, repeatable opts, aligned `--help` renderer (`ArgDescriptor`, `ArgValue<.gnu>`) |
| [math_linalg](math_linalg/src/lib.fl) | `std`, `num_big`, `ecosystem/numerics`, `simd` | Re-export `num_big` types and provide complex arithmetic, dense matrix solvers, radix-2 FFTs and statistics |
| `observability` | `std`, `ecosystem/telemetry` | Algebraic-effect structured JSON Lines/logfmt logger, nested parent-child `SpanTracer`, `Counter`/`Gauge`/`Histogram` + Prometheus 0.0.4 text exporter |

### 6. Silver desktop and document components

| Package | Use |
|---|---|
| [`silver_desktop`](silver_desktop/src/lib.fl) | Access the native window, input and presentation API from `silver_window` |
| [`silver_editor`](silver_editor/README.md) | Edit UTF-8 documents, search, undo and render viewport text |
| [`silver_vterm`](silver_vterm/README.md) | Stream terminal bytes into a cell grid with scrollback |
| [`silver_grid`](silver_grid/README.md) | Display editor and terminal views on a shared grid surface |
| [`silver_markdown`](silver_markdown/README.md) | Parse Markdown, lay out blocks and render visible content |

The retained rendering path uses `silver_layout.visual_eq` for read-only
comparison of visual records. It uses total ordering for `f32` and `?f32`
measurements, distinguishing signed zeros and NaN payloads.

## Attribution & Third-Party Licenses

Many packages implement published algorithms, open standards (RFC/W3C/Khronos/Unicode), or bind to system C ABIs (`libvulkan`, `libwayland-client`, `libLLVM`, Linux `io_uring`). Original authors, papers, specifications, and upstream license notices (including bundled [`LICENSE-ariadne`](diagnostic/LICENSE-ariadne), [`LICENSE-width`](source_map/LICENSE-width), and [`LICENSE-UNICODE`](unicode_kit/LICENSE-UNICODE)) are listed in the repository-wide [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) and in individual package docs/headers.

# Flurry infrastructure packages

The `flurry-infra` umbrella groups Tier 3 libraries built on `library/` (Tier 1)
and `ecosystem/` (Tier 2). Its [manifest](package.fl) lists every member.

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

## Flurry Language Sweet Spots Showcased

- **Runtime-dependent Allocator paradigm & Zero-`AllocErr`**: containers and parsers parameterize `.A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default`, use `DecideAllocErr`/`deliver_alloc`, and are natively verified with `DefaultAllocator`, `ArenaAllocator`, and `FixedBufferAllocator`.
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

## Other selected packages

### 1. High-Performance Data Structures (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `slot_map` | `std` | 64-bit `BitVec`-packed ABA-safe generational `SlotMap` + dense ECS `SecondaryMap` + `AsCell` views |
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

### 3. Data Formats, Wire Encodings & Compression (5)
| Package | Dependencies | Highlights |
|---|---|---|
| `codec_base` | `std`, `ecosystem/encoding` | RFC 4648 Base64 (Std/URL), Base32 (Std/Crockford), Hex, RFC 3986 Percent, ULEB128/SLEB128/ZigZag; implements `WireEncode` |
| `json_kit` | `std`, `ecosystem/serialization` | RFC 8259 DOM + UTF-16 surrogate pairs, zero-copy `JsonScanner`, RFC 6901 JSON Pointer, pretty emitter; implements `Serialize<.json>`/`Deserialize<.json>` |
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
| `math_linalg` | `std`, `ecosystem/numerics` | Arbitrary-precision `BigInt`, GCD `Rational` (`Field`/`OrderedField`), `Complex` (`Field`), dense `Matrix` + partial-pivoting LU/det/solve/inverse, Radix-2 Cooley-Tukey FFT/IFFT |
| `observability` | `std`, `ecosystem/telemetry` | Algebraic-effect structured JSON Lines/logfmt logger, nested parent-child `SpanTracer`, `Counter`/`Gauge`/`Histogram` + Prometheus 0.0.4 text exporter |

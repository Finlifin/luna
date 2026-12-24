# Flurry Official Tier 2 Ecosystem Protocols (`lang.flurry`)

This directory contains Flurry's **27 official Tier 2 thin protocol packages** under the `lang.flurry` organization namespace.

Every package in `ecosystem/` sits strictly **outside** the six Tier 1 builtin packages (`library/{builtin,meta,build,attrs,std,verification}`) and enjoys **zero compiler privilege**: no implicit prelude injection, no orphan-rule exemption, no `.symbol'builtin` access, and no `__flurry_*` internal attribute keys.

---

## Three-Tier Package Architecture

Flurry enforces a strict, acyclic three-tier boundary (`Tier 3 -> Tier 2 -> Tier 1`):

| Tier | Location / Scope | Core Responsibility | Explicitly Forbidden (Anti-Bloat Red Line) |
|---|---|---|---|
| **Tier 1: Six Builtin Packages** | `library/{builtin,meta,build,attrs,std,verification}` (`lang.flurry.*`) | Compiler-coupled primitives (`Tuple`, `Array`, `Slice`, `BitVec`, `?T`, `!E T`), `Once`/`Clone`/`Copy`/`Drop`, operators & pattern views, `builtin.math`/`meta.math` LLVM wrappers, CMTT & reflection (`meta`), official `^attrs.*` (`__flurry_*`), `build`, OS/IO/allocators/core collections/UTF-8 `String`/minimal `Continuation`+`StackPool` (`std`), and `verification`. | Regex engines, serialization formats (JSON/CBOR/TOML), HTTP/TLS/gRPC, SQL/ORM, cryptographic primitives/digests, PRNG/CSPRNG engines, calendars/timezones/`tzdata`, compression/non-UTF-8 charsets, high-level Unicode tables (UAX #29/UAX #15/UCA), media/color codecs, ML/tensor/GPU backends, concrete telemetry exporters, concrete async reactors/executors (`io_uring`/`epoll`), CLI/config parsers, runtime validation/schema engines, and property-testing/benchmarking runners. |
| **Tier 2: Official Thin Protocol Packages** | `ecosystem/<pkg>/` (27 packages, `lang.flurry.<pkg>`) | Parameterized traits (`where tag: Symbol`), same-name `pure comptime trait` duals, thin `effect` / `async effect` / `effect enum` contracts, domain error enums (`*Err`), pure value descriptors, `template test` hooks, and plain domain-prefixed metadata `attrs` so arbitrary Tier 3 libraries interoperate via `derive Trait<.tag>.use(strategy)` and `.use(handler)`. | Any concrete engine, state machine, lookup table, or OS/hardware driver: no JSON/HTTP/SQL/CLI/flag parsers, no SHA/AES/ChaCha/PCG implementations, no `io_uring`/`epoll` loops, no DFA/NFA/PEG engines, no UCD/CLDR/DUCET/`tzdata` tables, no PNG/Opus/CUDA/BLAS backends, no `dlopen` loaders, and no implicit global allocation or hardcoded `SystemAllocator`. |
| **Tier 3: Community & Vendor Implementations** | External packages (`json_lib`, `cbor_lib`, `blake3`, `pcg_rng`, `io_uring_rt`, `silver`, `postgres`, `zstd_flurry`, `tzdata_iana`, `regex_dfa`, `icu4x_flurry`, `cuda`, `otel_exporter`, `quickcheck_flurry`, ...) | Concrete engines, named derivation strategies (`pub derive fn without_allocation for Serialize<.json>`), `.as(View)` `newtype` adapters for foreign types, effect handlers (`.use(io_uring_rt)`), and pipeline-projection backends. | Standard package coherence & orphan rules apply; no `.symbol'builtin`, no `__flurry_*` keys, and no unauthorized `^attrs.derivation.default` on open `Symbol` protocol parameters. |

---

## Dependency DAG

All dependencies flow strictly downward from Tier 2 to Tier 1 and acyclically within Tier 2:

```text
Tier 1 (6 Builtin Packages — library/)
  builtin ──▶ meta ──▶ attrs ──▶ build ──▶ std ──▶ verification
     ▲         ▲        ▲         ▲         ▲
     └─────────┴────────┴─────────┴─────────┘ (unidirectional; Tier 1 never depends on Tier 2)

Tier 2 (27 Official Thin Protocol Packages — ecosystem/)
  Independent Roots (21):
    serialization   encoding     compression   validation   schema
    async_runtime   wire         database      telemetry    digest
    random          datetime     cli           config       numerics
    color           collections_ext
    regex_protocol  parser_protocol            unicode_protocol
    ffi_bridge

  Tier 2 -> Tier 2 Edges (6 packages, 7 edges — acyclic):
    crypto          ──▶ digest
    http            ──▶ wire, async_runtime
    media           ──▶ color
    tensor_protocol ──▶ numerics
    testing         ──▶ random
    plugin_abi      ──▶ ffi_bridge
```

---

## Complete Catalog of All 27 Tier 2 Packages

### 1. Data Interchange, Encoding & Schema (5 Packages)

| Package | Tier 2 Deps | Key Exported Contracts | Excluded (Tier 3) |
|---|---|---|---|
| [`serialization`](./serialization/README.md) | — | `Serialize<format>`, `Deserialize<format>`, `StreamingSerialize<format>`, `ZeroCopyDeserialize<format>`, `Schema<format>`, `ComptimeSerialize`, `ComptimeDeserialize`, `SerializeErr`/`DeserializeErr`/`SchemaErr`, `serialization.attrs` | JSON/CBOR/TOML/YAML/Protobuf state machines and encoders |
| [`encoding`](./encoding/README.md) | — | `TextCodec<charset>`, `WireEncode<scheme>`, `ComptimeTextCodec`, `ComptimeWireEncode`, `CharsetInfo`, `PaddingMode`, `UnmappablePolicy`, `CodecErr`, `encoding.attrs` | UTF-16/Shift-JIS/GB18030/Latin-1/Base64/Hex/Percent tables and codecs |
| [`compression`](./compression/README.md) | — | `Compress<codec>`, `Decompress<codec>`, `BoundedCompress<codec>`, `ComptimeCompress`, `ComptimeDecompress`, `FlushMode`, `CompressStatus`, `CompressionLevel`, `CompressErr`, `compression.attrs` | gzip/zlib/zstd/lz4/brotli/deflate compression engines |
| [`validation`](./validation/README.md) | — | `Validate<profile>`, `ComptimeValidate<profile>`, `ValidationReport`, `ValidationIssue`, `ValidationErr`, `validation.attrs` | Rule evaluation engines, email/URL/regex validators |
| [`schema`](./schema/README.md) | — | `SchemaDescribe<spec>`, `ComptimeSchemaSummary<spec>`, `SchemaDoc`, `SchemaProperty`, `SchemaPrimitiveKind`, `SchemaSpecErr`, `schema.attrs` | JSON Schema / OpenAPI / Protobuf document emitters and generators |

### 2. Async Runtime, Networking, Persistence & Telemetry (5 Packages)

| Package | Tier 2 Deps | Key Exported Contracts | Excluded (Tier 3) |
|---|---|---|---|
| [`async_runtime`](./async_runtime/README.md) | — | `Executor`, `TaskSpawner`, `Reactor`, `Timer`, `AsyncReader`, `AsyncWriter`, `WakerHandle`, `PollState`, `Interest`, `TaskId`, `RawIoHandle`, `AsyncRuntimeOps` (`async effect`), `read_async`/`write_async`/`flush_async`, `AsyncRuntimeErr` | `io_uring`/`epoll`/`kqueue`/IOCP event loops, thread pools, Silver UI frame scheduler |
| [`wire`](./wire/README.md) | — | `Codec<proto>`, `UriView`, `OwnedUri`, `WireErr` | Concrete frame parsers, URI percent-decoders, TLS/framing transports |
| [`http`](./http/README.md) | `wire`, `async_runtime` | `Method`, `Version`, `StatusCode`, `HeaderEntry`, `Headers`, `HttpBody`, `HttpRequest`, `HttpResponse`, `HttpService`, `Middleware`, `HttpErr` | HTTP/1.1/2/3 parsers, HPACK/QPACK, TLS, routers, HTTP client/server implementations |
| [`database`](./database/README.md) | — | `ToSql<dialect>`, `FromSql<dialect>`, `FromRow<dialect>`, `Executor<dialect>`, `Connection<dialect>`, `Transaction<dialect>`, `RowCursor`, `SqlParamSink`, `RowAccessor`, `SqlValueRef`, `IsolationLevel`, `SqlErr`, `database.attrs` | Postgres/MySQL/SQLite wire protocols, connection pools, ORMs, migrations |
| [`telemetry`](./telemetry/README.md) | — | `Log`, `Trace`, `Metric` effects, `Severity`, `SpanId`, `FieldScalar`, `LogField`, `LogValue`, `StructuredField`, `LogFieldSink`, `ComptimeLogScalar`, `TelemetryErr`, `telemetry.attrs` | OTLP/Prometheus/StatsD/JSON exporters, samplers, sinks, log formatters |

### 3. Security, Entropy, Time, CLI & Configuration (6 Packages)

| Package | Tier 2 Deps | Key Exported Contracts | Excluded (Tier 3) |
|---|---|---|---|
| [`digest`](./digest/README.md) | — | `Digest<alg>`, `ExtendableOutput<alg>`, `ComptimeDigest<alg>`, `ComptimeExtendableOutput<alg>`, `DigestErr` | SHA-2/SHA-3/BLAKE3/Keccak/MD5 compression functions |
| [`crypto`](./crypto/README.md) | `digest` | `Mac<alg>`, `Aead<alg>`, `Kdf<alg>`, `Signer<alg>`, `Verifier<alg>`, `DigestSigner<alg>`, `DigestVerifier<alg>`, `KeyExchange<alg>`, `ConstantTimeEq`, `Zeroize`, `ZeroizeOnDrop`, `csprng_fill`, `CryptoErr` | AES-GCM, ChaCha20-Poly1305, Ed25519, X25519, HKDF, Argon2 implementations |
| [`random`](./random/README.md) | — | `RngCore`, `CryptoRng`, `SeedableRng`, `RngExt`, `Distribution<T>`, `Uniform<T>`, `ComptimeRngCore`, `random_bytes`/`random_u64` effects, `RngErr` | PCG, Xoshiro, ChaCha20-DRBG, SplitMix, statistical sampling engines |
| [`datetime`](./datetime/README.md) | — | `Calendar<system>`, `TimeZone`, `DateTimeFormat<fmt>`, `ComptimeCalendar`, `ComptimeDateTimeFormat`, `CivilDate`, `CivilTime`, `UtcOffset`, `Weekday`, `system_clock`/`local_timezone` effects, `DateTimeErr` | Gregorian/ISO-8601/lunar engines, IANA `tzdata` database, RFC 3339 formatters |
| [`cli`](./cli/README.md) | — | `FromArgs<style>`, `ArgValue`, `ArgDescriptor`, `CliErr`, `cli.attrs` | POSIX/GNU flag lexers, subcommand routers, help/completion generators |
| [`config`](./config/README.md) | — | `ConfigLoad<format>`, `ConfigSource`, `ComptimeConfigLoad<format>`, `config_get`/`config_get_or`/`config_require` effects, `ConfigErr`, `config.attrs` | `.env`/INI/TOML/YAML/JSON file loaders, env-merge engines, watchers |

### 4. Compute, Algebra, Color, Media & Extended Collections (5 Packages)

| Package | Tier 2 Deps | Key Exported Contracts | Excluded (Tier 3) |
|---|---|---|---|
| [`numerics`](./numerics/README.md) | — | Algebraic hierarchy (`Semigroup`, `Monoid`, `Group`, `Ring`, `CommutativeRing`, `Field`), `VectorSpace`, `InnerProductSpace`, `NormedSpace`, `MetricSpace`, `Module`, `LinearMap`, comptime algebraic duals, `NumericErr` | Arbitrary-precision arithmetic, BLAS/LAPACK solvers, matrix/FFT engines |
| [`tensor_protocol`](./tensor_protocol/README.md) | `numerics` | `TensorStorage<device>`, `TensorView`, `HostTensorAlloc`, `TensorOp<backend>`, `AlgebraicTensorOp<backend>`, `Differentiable<mode>`, `ScalarDifferentiable<mode>`, `GpuProjection<target>`, `DeviceStream`, `BlockDim`/`GridDim`/`LaunchBounds`, `TensorErr`, `tensor_protocol.attrs` | Dynamic `Tensor` runtime containers, autograd tapes, CUDA/cuBLAS/Metal/Vulkan kernels |
| [`color`](./color/README.md) | — | `ColorSpace<space>`, `ComptimeColorSpace<space>`, `ColorConvert`, `GamutMap`, `PixelLayout`, `ColorErr` | sRGB/OKLCH/Display-P3/ACEScg conversion matrices, ICC profile engines |
| [`media`](./media/README.md) | `color` | `ImageEncode<fmt>`, `ImageDecode<fmt>`, `StreamingImageDecode<fmt>`, `AudioCodec<fmt>`, `MediaContainerProbe`, `ImageDescriptor`, `AudioDescriptor`, `MediaErr` | PNG/JPEG/WebP/QOI/WAV/Opus/FLAC codecs and demuxers |
| [`collections_ext`](./collections_ext/README.md) | — | `PersistentSeq`, `PersistentMap`, `GraphView`, `DirectedGraphView`, `MutGraph`, `GenerationalArena`, `GenerationKey`, `SoaTable`, `SoaColumnView`, `EdgeDirection`, `GraphErr`, `collections_ext.attrs` | RRB-Tree/HAMT, CSR/adjacency graph engines, ECS/SlotMap/SoA storage engines |

### 5. Language Protocols, Unicode, Testing & FFI/Plugin ABI (6 Packages)

| Package | Tier 2 Deps | Key Exported Contracts | Excluded (Tier 3) |
|---|---|---|---|
| [`regex_protocol`](./regex_protocol/README.md) | — | `RegexMatchOps`, `RegexCapturesOps`, `RegexReplace`, `PatternCompile<flavor>`, `PatternMatchCode<T>`, `DynamicRegexCompile<flavor>`, `ComptimeRegexMatchOps`, `RegexSpan`, `RegexFlags`, `MatchAnchor`, `CaptureGroupInfo`, `RegexErr`, `regex_protocol.attrs` | DFA/NFA/PikeVM/backtracking matchers, regex parsers, Unicode property tables |
| [`parser_protocol`](./parser_protocol/README.md) | — | `TokenSource`, `Parser<grammar>`, `AllocParser<grammar>`, `StreamingParser<grammar>`, `ErrorRecoveringParser<grammar>`, `ComptimeParser<grammar>`, `ComptimeParserCompiler<grammar>`, `CompiledParserCode`, `ParseCursor`, `CursorCheckpoint`, `ParseSpan`, `Associativity`, `PrecedenceLevel`, `ParseStep`, `ParseDiagnostic`, `ParseErr`, `parser_protocol.attrs` | PEG/Packrat/LL/LR/GLR/Pratt execution engines, grammar DSL compilers, lexers |
| [`unicode_protocol`](./unicode_protocol/README.md) | — | `Segmenter<boundary>`, `Normalizer<form>`, `Collator<tailoring>`, `CaseMapper<locale>`, `UnicodeProperties<version>`, comptime duals (`ComptimeSegmenter`, `ComptimeNormalizer`, `ComptimeCollator`, `ComptimeCaseMapper`, `ComptimeUnicodeProperties`), `TextSegment`, `BoundaryKind`, `NormalizationForm`, `QuickCheckAnswer`, `CollationStrength`, `CaseFirst`, `CollationOptions`, `CaseMappingKind`, `LocaleTag`, `GeneralCategory`, `EastAsianWidth`, `UnicodeErr`, `unicode_protocol.attrs` | UCD/CLDR/DUCET lookup tries, UAX #29/UAX #15/UTS #10/UAX #9/UAX #14 engines |
| [`testing`](./testing/README.md) | `random` | `Arbitrary<strategy>`, `AllocArbitrary<strategy>`, `Shrink`, `Bencher`, `TestReporter`, `BenchReporter`, `ComptimeArbitrary<strategy>`, `ComptimeShrink`, `record_assertion`/`test_note` effects, `template test property_case`, `TestOutcome`, `TestCaseInfo`, `PropertyConfig`, `BenchSummary`, `TestErr`, `testing.attrs` | QuickCheck/PropTest shrinker & fuzzer engines, Criterion benchmark runners, JUnit/TAP formatters |
| [`ffi_bridge`](./ffi_bridge/README.md) | — | `FfiMarshal<abi>`, `FfiBorrowedMarshal<abi>`, `ForeignDrop<abi>`, `FfiLayoutCheck<abi>`, `CallingConvention`, `RawForeignAddr`, `FfiSliceRepr<T>`, `FfiStrRepr`, `ForeignLayoutSpec`, `FfiMarshalErr`, `ffi_bridge.attrs` | C/Win32/JNI/Python/WASM bridges, `dlopen`/`LoadLibrary`, bindgen/`libffi` thunks |
| [`plugin_abi`](./plugin_abi/README.md) | `ffi_bridge` | `StableAbi`, `PluginInterface<interface>`, `PluginLifecycle`, `AbiDescriptor`, `PluginHeader`, `PluginInfoHeader`, `PluginState`, `PLUGIN_HEADER_MAGIC`, `split_type_id`, `check_plugin_header` (`^abi(.c)`), `verify_plugin_header`, `PluginAbiErr`, `plugin_abi.attrs` | Dynamic library loaders, WASM/IPC plugin sandboxes, hot-reload watchers |

---

## Standard Package Layout & Conventions

Every package in `ecosystem/<pkg>/` follows the standard Flurry package layout:

```text
ecosystem/<pkg>/
├── package.fl      -- Comptime Flurry manifest (`pub const PACKAGE = { namespace, name, version, entry, implicit_prelude, description, dependencies }`; implicit built-in packages are omitted, only `std` and external/sibling packages are declared)
├── README.md       -- Package boundary, excluded Tier 3 responsibilities, exported APIs, usage sketch
└── src/
    ├── lib.fl      -- Package root + clean `pub use` re-exports (no name collision with child files)
    └── *.fl        -- Focused submodules (`errors.fl`, `types.fl`, `traits.fl`, `comptime_traits.fl`, etc.)
```

### Mandatory Flurry Language Invariants

All Tier 2 packages are written in **final-design Flurry** (never compromised for temporary compiler gaps):

1. **Native Optional & Error Types Only**: Zero `Option` or `Result` enums — exclusively `?T`, `!E T`, `![E1, E2] T`, `null`, `x?`, `x!`, and `error E.Variant`.
2. **Unified Dot-Separated Paths**: All module, type, and import paths use `a.b.c` (never `::`).
3. **Zero Compiler Internals**: No `.symbol'builtin` anywhere in `ecosystem/`; all primitives and facilities come through Tier 1 public exports.
4. **Open Domain Attributes (Zero `__flurry_*`)**: Domain metadata modules (`<pkg>.attrs`) emit plain domain-prefixed keys (e.g., `{ serialization_rename: name }`, `{ validation_min_len: n }`, `{ regex_protocol_flavor: tag }`) so stacked attributes coexist cleanly without occupying the compiler-reserved `__flurry_*` namespace. Official compiler attributes (`^attrs.abi(...)`, `^attrs.stable_since(...)`) are imported from Tier 1 `attrs`.
5. **Dual-Phase Comptime Semantics**: `pure comptime trait Comptime*` duals use `self` value-reference semantics (zero `*self`, `.ref`, or `.*`) and share exact method names with their runtime counterparts (zero `comptime_` method prefixes).
6. **Runtime-Dependent Allocator & Default-Allocator Zero-`AllocErr` Paradigm**: Every allocator-bearing struct or method accepts Flurry's runtime-dependent allocator clause:
   ```flurry
   where
       .A: Type = DefaultAllocator,
       requires A :- Allocator,
       quote .allocator: lift *A = DefaultAllocator.default,
   ```
   Allocating APIs eliminate `AllocErr` when `Id<allocator> == Id<DefaultAllocator.default>` and keep `![AllocErr]` otherwise via `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}` (e.g. `-> !DecideAllocErr(allocator) T` or `-> !DecideAllocErr(allocator) !DomainErr T`). No Tier 2 package hardcodes `SystemAllocator`, exposes `GLOBAL`, or hides heap allocation.
7. **Unified `builtin.Slice`**: Slices use `builtin.Slice<T>` (re-exported by `std.collections.Slice`); there is no separate `MutSlice` type.
8. **Coherence & Explicit Derivation**: Open `Symbol`-parameterized traits never register global `^attrs.derivation.default` strategies; Tier 3 packages export named strategies invoked via `derive Trait<.tag>.use(provider.strategy) for MyType;` and adapt foreign types through transparent `newtype` views with `.as(View)`.
9. **Naming & Syntax Hygiene**: Error enums use `PascalCaseErr` with `PascalCase` variants; ordinary enums use `snake_case` variants; `Type`-returning functions use `PascalCase`; logical operators are `and`/`or`/`not`; comments use `--` and `{- -}`; no `extern` keyword; no trailing `};`.

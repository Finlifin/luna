# Third-Party Notices, Attributions, and Algorithm Origins

This repository (**Flurry & Luna**) is licensed under the **Mozilla Public License Version 2.0 (MPL-2.0)**; see [LICENSE](LICENSE).

Flurry's compiler, standard library, and infrastructure packages stand on decades of open research, open standards, and open-source engineering. This document records:

1. **Bundled Upstream Licenses & Direct Specification / C-ABI Bindings** where upstream license texts or copyright notices apply directly.
2. **Third-Party Rust Crates** used to build the `luna` compiler.
3. **Clean-Room Implementations of Published Algorithms, Papers, RFCs, and Reference Designs** across `compiler/`, `compiler-neo/`, `library/`, and `packages/`, crediting the original authors and noting upstream reference licenses where relevant.

> Unless explicitly marked as containing derived data tables or C-ABI definitions from an upstream specification, the Flurry (`.fl`) and Rust (`.rs`) implementations in this repository are written from scratch in clean-room style based on the published papers, RFCs, and specifications cited below.

---

## 1. Bundled Upstream License Files & Data / ABI Notices

| Component | Upstream Source & Author(s) | License | Bundled Notice |
|---|---|---|---|
| [`packages/diagnostic`](packages/diagnostic/) | Layout specification & test target: [Ariadne 0.5.1](https://github.com/zesterer/ariadne) by Joshua Barretto | `MIT` | [packages/diagnostic/LICENSE-ariadne](packages/diagnostic/LICENSE-ariadne) |
| [`packages/source_map`](packages/source_map/) | Scalar display-width run tables generated from [`unicode-width` 0.1.14](https://github.com/unicode-rs/unicode-width) by The Rust Project Developers | `MIT` (upstream `MIT OR Apache-2.0`) | [packages/source_map/LICENSE-width](packages/source_map/LICENSE-width) |
| [`packages/unicode_kit`](packages/unicode_kit/) | Character property & normalization tables generated from Unicode Character Database (UCD) 16.0.0 by Unicode, Inc. | `Unicode-3.0` | [packages/unicode_kit/LICENSE-UNICODE](packages/unicode_kit/LICENSE-UNICODE) |
| [`packages/vk_kit`](packages/vk_kit/) | C-ABI structures, constants, and dynamic `libvulkan` loader matching Khronos Vulkan 1.3+ Specification / [Vulkan-Headers](https://github.com/KhronosGroup/Vulkan-Headers) by The Khronos Group Inc. | `Apache-2.0 OR MIT` (upstream headers) | — |
| [`packages/wgpu_kit`](packages/wgpu_kit/) | Portable GPU types & concepts following the [W3C WebGPU Specification](https://www.w3.org/TR/webgpu/) by W3C GPU for the Web Community Group, bridged to Khronos Vulkan 1.3 | `W3C` / `Apache-2.0 OR MIT` (specs) | — |
| [`packages/silver_grid`](packages/silver_grid/) | [Khronos OpenGL headers](https://github.com/KhronosGroup/OpenGL-Registry) and [EGL platform definitions](https://github.com/KhronosGroup/EGL-Registry) by The Khronos Group Inc. | MIT-style header notices | See [Studio notices](demos/silver/studio/NOTICE.txt) |
| [`packages/silver_editor`](packages/silver_editor/) | Column widths through `source_map`, generated from `unicode-width` 0.1.14 by The Rust Project Developers | MIT | [packages/source_map/LICENSE-width](packages/source_map/LICENSE-width) |
| [`packages/silver_window`](packages/silver_window/) | Dynamic `libwayland-client.so.0` C-ABI bindings for [Wayland](https://wayland.freedesktop.org/) by Kristian Høgsberg & contributors | `MIT` (runtime library / protocol) | — |
| [`packages/uring_rt`](packages/uring_rt/) | Linux `uapi/linux/io_uring.h`, `epoll`, and `eventfd` kernel ABI definitions by Jens Axboe & Linux kernel contributors | `GPL-2.0-only WITH Linux-syscall-note` (kernel UAPI) | — |
| [`packages/llvm_kit`](packages/llvm_kit/) & [`compiler/luna/src/host/`](compiler/luna/src/host/) | Dynamic `libLLVM` / LLVM-C API bindings for the [LLVM Project](https://llvm.org/) | `Apache-2.0 WITH LLVM-exception` (runtime library) | — |
| [`library/std/hash/rapid.fl`](library/std/hash/rapid.fl) | Clean-room implementation using the published mixing construction and odd secret constants from [rapidhash](https://github.com/Nicoshev/rapidhash) (Nicolas De Carli) and [wyhash](https://github.com/wangyi-fudan/wyhash) (Wang Yi) | `MIT` (rapidhash) / `Unlicense` (wyhash) | — |

---

## 2. Third-Party Rust Crates Used in `luna`

The `luna` compiler workspace ([Cargo.toml](Cargo.toml)) depends on the following Rust crates:

| Crate | Author(s) / Project | License |
|---|---|---|
| `ariadne` 0.5.1 | Joshua Barretto | `MIT` |
| `bitflags` 2.9.4 | The Rust Project Developers | `MIT OR Apache-2.0` |
| `internment` 0.8.6 | David Roundy | `ISC` |
| `libc` 0.2.176 | The Rust Project Developers | `MIT OR Apache-2.0` |
| `memmap2` 0.2.3 | Dan Burkert, Evgeniy Reizner | `MIT OR Apache-2.0` |
| `once_cell` 1.21.3 | Aleksey Kladov | `MIT OR Apache-2.0` |
| `parking_lot` 0.12.4 | Amanieu d'Antras | `MIT OR Apache-2.0` |
| `rustc-arena-modified`, `rustc_data_structures`, `rustc_span`, `rustc-hash` | The Rust Project Developers | `MIT OR Apache-2.0` |
| `smallvec` 1.15.1 | The Servo Project Developers | `MIT OR Apache-2.0` |
| `stacker` 0.1.25 | Alex Crichton, Simonas Kazlauskas | `MIT OR Apache-2.0` |
| `thin-vec` 0.2 | Alexis Beingessner / Mozilla | `MIT OR Apache-2.0` |

---

## 3. Language Design & Compiler Mechanisms (`compiler/`, `compiler-neo/`, `docs/`)

| Component | Algorithm / Mechanism | Original Author(s) & Reference | Upstream / Reference License |
|---|---|---|---|
| Zig Compiler (`compiler/{semantic_pool,body_ir,fcu_iir}`, `compiler-neo/{syntax,hir,pool,body_ir,iir}`) | Data-oriented design with flat structure-of-arrays AST, HIR and IR stores, compact `(tag, data) + extra` records, pre-interned indices for common constants and a global semantic pool partitioned into lanes. The in-flight body budget also draws on Zig’s `air_bytes` accounting. These are clean-room implementations in Luna. | Andrew Kelley and Zig contributors, [ziglang/zig](https://github.com/ziglang/zig), [Ast](https://github.com/ziglang/zig/blob/master/lib/std/zig/Ast.zig) and [InternPool](https://github.com/ziglang/zig/blob/master/src/InternPool.zig) | [MIT](https://github.com/ziglang/zig/blob/master/LICENSE) · Copyright (c) Zig contributors |
| Type System (`compiler/fcu_elab`, `docs/type/`) | Two-Level Type Theory (2LTT) | Danil Annenkov, Paolo Capriotti, Nicolai Kraus, Christian Sattler (*Two-Level Type Theory and Applications*, *LMCS* 2023) | Academic paper |
| Staged Metaprogramming (`compiler/comptime_vm/src/cmtt.rs`, `docs/comptime/`) | Contextual Modal Type Theory (CMTT) | Aleksandar Nanevski, Frank Pfenning, Brigitte Pientka (*Contextual Modal Type Theory*, *ACM TOCL* 2008) | Academic paper |
| Algebraic Effects & Continuations (`compiler/fcu_iir/src/inline_effects.rs`, `compiler/luna/src/host/fcu_continuations.rs`) | Algebraic Effect Handlers, Generalized Evidence Passing, & Multi-Prompt Delimited Control | Gordon Plotkin & Matija Pretnar (*Handlers of Algebraic Effects*, ESOP 2009); Daan Leijen (Koka); Ningning Xie & Daan Leijen (*Effect Handlers in Haskell, Evidently*, ICFP 2020; *Generalized Evidence Passing for Effect Handlers*, ICFP 2021); Daan Leijen (`libmprompt`) | `Apache-2.0` (Koka) / `MIT` (`libmprompt`) |
| Pattern Decision DAGs (`compiler/pattern_automata`, `compiler/fcu_iir/src/match_dag_emit.rs`) | Pattern Matrix Compilation to Decision Trees / DAGs & Exhaustiveness Witnesses | Luc Maranget (*Compiling Pattern Matching to Good Decision Trees*, ML Workshop 2008; *Warnings for Pattern Matching*, *JFP* 2007) | Academic paper |
| BitVec Superoptimization & SAT (`compiler/bitvec_opt`, `compiler/fcu_iir/src/bitvec_region_emit.rs`) | Tseitin CNF Encoding, CDCL SAT Solving, & CEGIS Program Synthesis | Grigori Tseitin (1968); João Marques-Silva & Karem Sakallah (GRASP, 1996); Matthew Moskewicz et al. (Chaff, DAC 2001); Armando Solar-Lezama (Sketch / CEGIS, 2008); Sumit Gulwani et al. (*Synthesis of Loop-Free Programs*, PLDI 2011); Raimondas Sasnauskas et al. (Souper, 2017) | Academic papers / `Apache-2.0` (Souper) |
| SIMD Byte Scanning & UTF-8 Validation (`compiler/fcu_iir/src/scan_loop_emit.rs`, `docs/program-synthesis/`) | Vectorized Byte Classification (`pshufb` nibble LUT), First-Event Scanning, & Parallel UTF-8 Validation | Geoff Langdale & Daniel Lemire (`simdjson`, *VLDB Journal* 2019); John Keiser & Daniel Lemire (*Validating UTF-8 in Less Than One Instruction Per Byte*, *SPE* 2021); Wojciech Muła & Daniel Lemire (2018) | `Apache-2.0 OR MIT` (`simdjson`) |
| Propositional Type Constraints (`compiler/fcu_ptc`) | Congruence Closure & Nelson–Oppen Theory Combination | Peter J. Downey, Ravi Sethi & Robert Endre Tarjan (*Variations on the Common Subexpression Problem*, *JACM* 1980); Greg Nelson & Derek C. Oppen (*Simplification by Cooperating Decision Procedures*, *ACM TOPLAS* 1979) | Academic papers |
| PEG Construction Macros (`compiler/macro_expander/src/peg.rs`) | Parsing Expression Grammars (PEG) | Bryan Ford (*Parsing Expression Grammars: A Recognition-Based Syntactic Foundation*, POPL 2004) | Academic paper |
| Source Formatter (`compiler/fmt`) | Wadler–Lindig Grouped Document Layout | Philip Wadler (*A Prettier Printer*, 1998); Christian Lindig (*Strictly Pretty*, 2000) | Academic papers |
| Demand-Driven Incremental Queries (`compiler/fcu`) | Memoized Query Graph & Early Cutoff (Salsa / `rustc` query architecture) | Niko Matsakis & Rust/Salsa contributors | `MIT OR Apache-2.0` (Salsa / `rustc`) |
| Cryptographic Hashing (`compiler/flurry_hash`) | SHA-256 & x86-64 SHA-NI Acceleration | NIST FIPS 180-4 (*Secure Hash Standard*) & Intel SHA Extensions | Public standard |
| Native C ABI (`compiler/fcu_iir/src/c_abi.rs`) | System V AMD64 Struct Aggregate Classification | Michael Matz, Jan Hubička, Andreas Jaeger, Mark Mitchell (*System V Application Binary Interface AMD64 Supplement*) | Public specification |

---

## 4. Builtin & Standard Library (`library/`)

| Module | Algorithm / Design | Original Author(s) & Reference | Upstream / Reference License |
|---|---|---|---|
| `library/std/collections/swiss_group.fl`, `hash_map.fl` | SwissTable 16-byte SIMD Control-Byte Open-Addressing Hash Table | Matt Kulukundis / Google Abseil (CppCon 2017); Rust `hashbrown` (Amanieu d'Antras et al.) | `Apache-2.0` (Abseil) / `MIT OR Apache-2.0` (`hashbrown`) |
| `library/std/hash/sip.fl` | SipHash-1-3 Keyed Pseudo-Random Function | Jean-Philippe Aumasson & Daniel J. Bernstein (*SipHash: a fast short-input PRF*, INDOCRYPT 2012) | `CC0-1.0` (reference) |
| `library/std/hash/rapid.fl` | RapidHash / WyHash 128-bit `mum` Mixing & 3-Lane Stripe Hashing | Nicolas De Carli ([rapidhash](https://github.com/Nicoshev/rapidhash)); Wang Yi ([wyhash](https://github.com/wangyi-fudan/wyhash)) | `MIT` (rapidhash) / `Unlicense` (wyhash) |
| `library/builtin/mem/slice.fl` | Heapsort (`sort_unstable_by`) & In-Place Stable Bottom-Up Merge Sort with Block Rotations (`sort_by`) | J. W. J. Williams (1964) & Robert W. Floyd (1964); M. A. Kronrod / Dudziński & Dydek | Classic algorithms |
| `library/builtin/text/`, `library/std/text/utf8.fl` | UTF-8 Encoding & Validation | Ken Thompson & Rob Pike (1992); RFC 3629 (F. Yergeau, 2003); Unicode Standard | Public standard |
| `library/std/sync/futex.fl`, `locks.fl` | Linux Futex-Based Mutex / Condvar / RwLock | Hubertus Franke, Rusty Russell, Matthew Kirkwood (Linux `futex(2)`, 2002); Ulrich Drepper (*Futexes Are Tricky*, 2004/2011) | Public kernel ABI / paper |

---

## 5. Infrastructure Packages (`packages/`)

### Data Structures & Memory Containers

| Package | Algorithm / Reference Design | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `bitset` | Word-packed BitSet, Hardware Popcount/Select & Run-Length Compressed `RunBitmap` | Classic word-level bitvectors; run-container concept inspired by Roaring Bitmaps (Daniel Lemire et al., *SPE* 2016) | Academic paper / `Apache-2.0` (CRoaring) |
| `bloom_filter` | Bloom Filter with Kirsch–Mitzenmacher Double Hashing & 64-bit HyperLogLog++ | Burton H. Bloom (1970); Adam Kirsch & Michael Mitzenmacher (*Less Hashing, Same Performance*, ESA 2006 / *RSA* 2008); Philippe Flajolet et al. (HyperLogLog, 2007); Stefan Heule, Marc Nunkesser & Alexander Hall (*HyperLogLog in Practice*, EDBT 2013) | Academic papers |
| `btree` | Cache-Friendly Configurable-Order B-Tree | Rudolf Bayer & Edward M. McCreight (1972); cache-oriented design inspired by Rust `alloc::collections::BTreeMap` | Academic paper / `MIT OR Apache-2.0` (`rust`) |
| `index_vec` | Newtype Typed Dense Indices & Secondary Tables | Design popularized by `rustc_index::IndexVec` (The Rust Project Developers) | `MIT OR Apache-2.0` (`rustc`) |
| `lru_cache` | Intrusive-Index O(1) LRU & S3-FIFO (Small / Main / Ghost) Cache | Juncheng Yang, Yazhuo Zhang, Ziyue Qiu, Yao Yue & K. V. Rashmi (*FIFO Queues Are All You Need for Cache Eviction*, SOSP 2023) | Academic paper |
| `ordered_map` | Insertion-Ordered Dense Hash Map / Set | Design popularized by [`indexmap`](https://github.com/indexmap-rs/indexmap) (bluss, Josh Stone & contributors) | `MIT OR Apache-2.0` (`indexmap`) |
| `persistent_collections` | Structural-Sharing Persistent Vector & Sorted Map | Rich Hickey (Clojure persistent trees) / Chris Okasaki (*Purely Functional Data Structures*, 1998) | Academic / classic design |
| `rope` | Persistent AVL-Balanced UTF-8 Rope | Hans-J. Boehm, Russ Atkinson & Michael Plass (*Ropes: an Alternative to Strings*, *SPE* 1995); Georgy Adelson-Velsky & Evgenii Landis (AVL trees, 1962) | Academic papers |
| `slot_map` | 64-bit Generational ABA-Safe SlotMap & Dense SecondaryMap | Sean Middleditch / Orson Peters ([`slotmap`](https://github.com/orlp/slotmap)) | `Zlib` (`slotmap`) |
| `small_vec` | Small-Buffer-Optimized Vector (`SmallVec<T, N>`) | Design popularized by LLVM `SmallVector` & Servo [`smallvec`](https://github.com/servo/rust-smallvec) | `MIT OR Apache-2.0` (`smallvec`) / `Apache-2.0 WITH LLVM-exception` |
| `soa_kit` | Reflection-Driven Struct-of-Arrays (`SoaVec`, `SoaTupleVec`) | Data-Oriented Design; container model inspired by Zig `std.MultiArrayList` (Andrew Kelley & Zig contributors) | `MIT` (Zig std) |
| `thin_vec` | Single-Pointer-Width Vector with Inline `{len, cap}` Header & Empty Sentinel | Design popularized by Mozilla [`thin-vec`](https://github.com/Gankra/thin-vec) (Alexis Beingessner / Mozilla) | `MIT OR Apache-2.0` (`thin-vec`) |
| `union_find` | Disjoint-Set Union by Size with Path Halving, Additive Potentials, & Rollback | Bernard A. Galler & Michael J. Fischer (1964); Robert Endre Tarjan & Jan van Leeuwen (1984) | Academic papers |

### Hashing, Cryptography, PRNG & Identifiers

| Package | Algorithm / Reference Design | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `aead_cipher` | ChaCha20, Poly1305, ChaCha20-Poly1305 & XChaCha20-Poly1305 | Daniel J. Bernstein (*ChaCha*, 2008; *The Poly1305-AES MAC*, 2005); Y. Nir & A. Langley (RFC 8439, 2018); S. Arciszewski (`draft-irtf-cfrg-xchacha`) | Public domain / IETF RFC 8439 |
| `crypto_hash` | SHA-256, SHA-512, BLAKE3 (+ XOF), HMAC-SHA256 & HKDF-SHA256 | NIST FIPS 180-4 (SHA-2); Jack O'Connor, Jean-Philippe Aumasson, Samuel Neves & Zooko Wilcox-O'Hearn ([BLAKE3](https://github.com/BLAKE3-team/BLAKE3), 2020); H. Krawczyk et al. (RFC 2104 HMAC, RFC 5869 HKDF) | `CC0-1.0 OR Apache-2.0` (BLAKE3) / Public RFCs |
| `hash_kit` | xxHash64, FNV-1a 64, MurmurHash3-32, CRC32 (IEEE & Castagnoli Slice-by-8), Adler-32 | Yann Collet ([xxHash](https://github.com/Cyan4973/xxHash)); Glenn Fowler, Landon Curt Noll & Kiem-Phong Vo (FNV-1a); Austin Appleby (MurmurHash3); Guy Castagnoli et al. (CRC32C, 1993); Michael E. Kounavis & Frank L. Berry (Slice-by-8, 2005); Mark Adler (Adler-32, RFC 1950) | `BSD-2-Clause` (xxHash) / Public domain (FNV, Murmur3) / RFC 1950 |
| `id_gen` | UUID v4/v7, ULID & 64-bit Snowflake | K. Davis, B. Peabody & P. Leach (RFC 9562, 2024); Alizain Feerasta ([ULID Spec](https://github.com/ulid/spec)); Douglas Crockford (Base32); Twitter Engineering (Snowflake, 2010) | Public RFC / `MIT` (ULID spec) |
| `prng` | PCG32, Xoshiro256++, SplitMix64, ChaCha20-DRBG, Bounded Ints, Box–Muller & Fisher–Yates | Melissa E. O'Neill (PCG, 2014); David Blackman & Sebastiano Vigna (Xoshiro256++, 2018); Guy L. Steele Jr., Doug Lea & Christine H. Flood (SplitMix64, OOPSLA 2014); Daniel J. Bernstein (ChaCha20); Daniel Lemire (*Fast Random Integer Generation in an Interval*, *ACM TOMACS* 2019); G. E. P. Box & M. E. Muller (1958); Ronald Fisher, Frank Yates & Richard Durstenfeld (1964) | `Apache-2.0 OR MIT` (PCG) / `CC0-1.0` (Xoshiro) / Academic papers |

### Numerics, Parsing, Formats, Compression & Text

| Package | Algorithm / Reference Design | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `apfloat`, `apint` | Arbitrary-Width Integer & Correctly Rounded Binary Floating-Point Arithmetic | IEEE 754-2019; concept inspired by LLVM `APInt` / `APFloat` (LLVM Project) | IEEE 754 / `Apache-2.0 WITH LLVM-exception` (LLVM) |
| `chrono_kit` | O(1) Proleptic Gregorian Calendar, ISO-8601 Weeks & RFC 3339 Codec | Howard Hinnant (*chrono-Compatible Low-Level Date Algorithms*, 2013); G. Klyne & C. Newman (RFC 3339); ISO 8601 | Public domain (Hinnant) / IETF RFC 3339 |
| `codec_base` | Base64, Base32 (RFC & Crockford), Hex, Percent Encoding, LEB128 & ZigZag | S. Josefsson (RFC 4648); Douglas Crockford (Base32); T. Berners-Lee et al. (RFC 3986); DWARF Standard (LEB128); Google Protocol Buffers (ZigZag) | Public standards / RFCs |
| `csv_kit` | RFC 4180 CSV/TSV Streaming Parser & Writer | Y. Shafranovich (RFC 4180, 2005) | IETF RFC 4180 |
| `diff_kit` | Myers O(ND) Diff, Unified Patch, Levenshtein, Damerau–Levenshtein & Jaro–Winkler | Eugene W. Myers (*An O(ND) Difference Algorithm and Its Variations*, *Algorithmica* 1986); Vladimir Levenshtein (1965); Frederick Damerau (1964); Matthew Jaro (1989) & William Winkler (1990) | Academic papers |
| `expr_parser` | Top-Down Operator Precedence Parsing | Vaughan R. Pratt (*Top Down Operator Precedence*, POPL 1973) | Academic paper |
| `fast_num` | Jeaiii Integer Formatting, Schubfach `f64` Formatting, Eisel–Lemire `f64` Parsing & SWAR Digit Scanning | James Anhalt ([`itoa-benchmark` / Jeaiii](https://github.com/jeaiii/itoa)); Raffaello Giulietti (*The Schubfach Way to Render Doubles*, 2020); Michael Eisel, Nigel Tao & Daniel Lemire (*Number Parsing at a Gigabyte per Second*, *SPE* 2021) | `MIT` (Jeaiii) / `Apache-2.0` (Schubfach / `fast_float`) |
| `glob_match` | Linear-Time Glob / Globstar & `.gitignore` Matcher | Russ Cox (*Simple and Fast Glob Matching*, 2017); POSIX `fnmatch`; Git `gitignore(5)` rules | Public articles / POSIX |
| `http_wire` | RFC 3986 URI, HTTP/1.1 Head & RFC 9112 Chunked Streaming Codec | T. Berners-Lee et al. (RFC 3986); R. Fielding et al. (RFC 9110, RFC 9112) | IETF RFCs |
| `json_kit`, `json_kit_neo` | RFC 8259 JSON & RFC 6901 JSON Pointer; Pattern-Enum & BitVec Streaming Scanner | T. Bray (RFC 8259); P. Bryan et al. (RFC 6901); structural scanning ideas informed by Langdale & Lemire (`simdjson`) | IETF RFCs |
| `lz_compress` | LZ4 Block, LZSS Sliding Window, PackBits RLE & Delta+ZigZag+Varint | Yann Collet ([LZ4 Block Format Specification](https://github.com/lz4/lz4)); James A. Storer & Thomas G. Szymanski (LZSS, *JACM* 1982); Apple PackBits RLE | `BSD-2-Clause` (LZ4 spec) / Academic paper |
| `math_linalg`, `num_big` | Arbitrary-Precision Arithmetic, LU Partial Pivoting & Radix-2 Cooley–Tukey FFT | Donald E. Knuth (*TAOCP Vol. 2*); James W. Cooley & John W. Tukey (*An Algorithm for the Machine Calculation of Complex Fourier Series*, 1965) | Classic algorithms |
| `regex_engine` | Linear-Time Thompson NFA & PikeVM | Ken Thompson (*Regular Expression Search Algorithm*, *CACM* 1968); Rob Pike (Sam/Plan 9 VM); Russ Cox (*Regular Expression Matching: the Virtual Machine Approach*, 2009) | Academic / classic articles |
| `semver_kit` | Semantic Versioning 2.0.0 | Tom Preston-Werner ([SemVer 2.0.0](https://semver.org/)) | `CC-BY-3.0` (SemVer spec) |
| `simd` | Portable Typed SIMD Vectors & Byte / UTF-8 / JSON Kernels | SIMD byte-scan & UTF-8 techniques informed by Langdale, Keiser & Lemire (`simdjson`) | `Apache-2.0 OR MIT` (`simdjson`) |
| `toml_cfg` | TOML v1.0.0 Parser & Layered Config | Tom Preston-Werner & TOML contributors ([TOML v1.0.0](https://toml.io/en/v1.0.0)) | `MIT` (TOML spec) |
| `yaml_kit` | YAML 1.2 Core Schema Parser & Emitter | Oren Ben-Kiki, Clark Evans & Ingy döt Net ([YAML 1.2.2](https://yaml.org/spec/1.2.2/)) | Public specification |

### Compiler Support, Diagnostics, Testing & Tooling

| Package | Algorithm / Reference Design | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `archive_kit` | GNU `ar` Archive Format & 32-bit Symbol Index | GNU Binutils / System V `ar` format specification | Public format |
| `automata` | ε-NFA Subset Construction & Moore DFA Minimization | Michael O. Rabin & Dana Scott (1959); Edward F. Moore (*Gedanken-experiments on Sequential Machines*, 1956) | Academic papers |
| `dataflow` | Iterative Monotone Dataflow Worklist Solver | Gary A. Kildall (*A Unified Approach to Global Program Optimization*, POPL 1973); John B. Kam & Jeffrey D. Ullman (1977) | Academic papers |
| `diagnostic` | Multi-Source Unicode Diagnostic Renderer | Layout target: [Ariadne 0.5.1](https://github.com/zesterer/ariadne) by Joshua Barretto | `MIT` ([LICENSE-ariadne](packages/diagnostic/LICENSE-ariadne)) |
| `dwarf_kit` | DWARF Version 4 Debug Information & Line Number Programs | DWARF Debugging Information Format Committee (*DWARF Standard v4*, 2010) | Public standard |
| `graph_kit` | CSR Graphs, Kosaraju–Sharir SCC, Kahn Topological Sort & Cooper–Harvey–Kennedy Dominators | S. Rao Kosaraju (1978) / Micha Sharir (1981); Arthur B. Kahn (1962); Keith D. Cooper, Timothy J. Harvey & Ken Kennedy (*A Simple, Fast Dominance Algorithm*, 2001) | Academic papers |
| `incremental` | Dynamic Memoized Query Database & Cycle Recovery | Demand-driven incremental computation model inspired by [Salsa](https://github.com/salsa-rs/salsa) (Niko Matsakis & contributors) | `MIT OR Apache-2.0` (Salsa) |
| `llvm_kit` | LLVM-C API Dynamic Wrapper | The LLVM Project ([LLVM-C API](https://llvm.org/)) | `Apache-2.0 WITH LLVM-exception` |
| `object_kit` | ELF64, PE/COFF & 64-bit Mach-O Binary Readers | Tool Interface Standard (ELF64); Microsoft PE/COFF Spec; Apple Mach-O ABI | Public specifications |
| `observability` | Structured JSON Lines / logfmt Logging & Prometheus 0.0.4 Text Exposition | Prometheus Authors ([Text Exposition Format 0.0.4](https://prometheus.io/docs/instrumenting/exposition_formats/)); Brandur Leach (logfmt) | `Apache-2.0` (Prometheus) |
| `pretty_print` | Grouped Width-Aware Document Layout | Philip Wadler (*A Prettier Printer*, 1998); Christian Lindig (*Strictly Pretty*, 2000) | Academic papers |
| `property_test` | Seeded Property-Based Testing, Shrinking & State-Machine Replay | Koen Claessen & John Hughes (*QuickCheck*, ICFP 2000); David R. MacIver (Hypothesis) | Academic papers / `BSD-3-Clause` / `MPL-2.0` |
| `regalloc` | Linear-Scan Register Allocation with Spill-Slot Reuse | Massimiliano Poletto & Vivek Sarkar (*Linear Scan Register Allocation*, *ACM TOPLAS* 1999) | Academic paper |
| `snapshot_test` | Golden Text & Directory Snapshot Testing | Workflow inspired by [`insta`](https://github.com/mitsuhiko/insta) (Armin Ronacher) | `Apache-2.0` (`insta`) |
| `source_map` | Packed Spans & Unicode Scalar Display Width Tables | Width tables from [`unicode-width` 0.1.14](https://github.com/unicode-rs/unicode-width) (The Rust Project Developers); line-break conventions from Ariadne 0.5.1 | `MIT` ([LICENSE-width](packages/source_map/LICENSE-width)) |
| `unicode_kit` | Unicode 16.0 Properties, Hangul/Canonical Normalization (UAX #15) & XID Identifiers (UAX #31) | Unicode, Inc. (UCD 16.0.0, UAX #15, UAX #31, UAX #11) | `Unicode-3.0` ([LICENSE-UNICODE](packages/unicode_kit/LICENSE-UNICODE)) |

### Async Runtime, Web, Graphics & Silver GUI Stack

| Package | Algorithm / Reference Design | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `uring_rt` | Thread-per-Core `io_uring` (`PBUF_RING`, `DEFER_TASKRUN`) & `epoll` Reactor | Linux `io_uring` subsystem by Jens Axboe & Linux kernel contributors (`uapi/linux/io_uring.h`) | `GPL-2.0-only WITH Linux-syscall-note` (kernel UAPI) |
| `web_kit` | Compressed Radix / Prefix HTTP Router & SSE Engine | Donald R. Morrison (PATRICIA / Radix Tree, *JACM* 1968); WHATWG Server-Sent Events | Academic paper / Public spec |
| `vk_kit` | Vulkan 1.3+ C-ABI Structs, Dynamic Rendering, Sync2 & Dynamic Loader | The Khronos Group Inc. (Vulkan 1.3 Specification & Vulkan-Headers) | `Apache-2.0 OR MIT` (Vulkan-Headers) |
| `wgpu_kit` | Portable WebGPU Abstraction & RenderGraph Barrier Synthesis | W3C GPU for the Web Community Group ([WebGPU Specification](https://www.w3.org/TR/webgpu/)); FrameGraph concept popularized by Yuriy O'Donnell (GDC 2017) | `W3C` (WebGPU spec) |
| `silver_desktop` | Desktop API facade over `silver_window` | Wayland contributors | See `silver_window` |
| `silver_draw` | GPU rendering and shader interfaces | Khronos Group Vulkan and W3C GPU for the Web Community Group WebGPU | [Vulkan](https://registry.khronos.org/vulkan/) and [WebGPU](https://www.w3.org/TR/webgpu/) specifications |
| `silver_editor` | Persistent AVL rope and indexed text viewports | Boehm, Atkinson and Plass, and the AVL authors credited under `rope` above. Width data credited under `source_map`. | [MIT notice for width data](packages/source_map/LICENSE-width) |
| `silver_grid` | Glyph outlines and instanced text rendering | [FreeType](https://freetype.org/), [Fontconfig](https://fontconfig.org/), Microsoft GDI and Khronos OpenGL, EGL and WGL | Platform APIs and system libraries |
| `silver_gui` | GUI composition and event handling | Silver drawing, windowing, layout and text components credited here | See component notices |
| `silver_i18n` | BCP-47 Locale Tags & Unicode CLDR Plural Rules | A. Phillips & M. Davis (RFC 5646 / BCP 47); Unicode Consortium (CLDR) | IETF RFC 5646 / `Unicode-3.0` |
| `silver_layout` | Flexbox & 2D CSS Grid Constraint Layout Solver | W3C CSS Flexible Box & CSS Grid Layout specifications | W3C specifications |
| `silver_raster` | Analytic 2D SDFs, Oklab/Oklch Perceptual Color & Linear-Light Compositing | Björn Ottosson ([Oklab / Oklch](https://bottosson.github.io/posts/oklab/), 2020); Inigo Quilez ([2D Distance Functions](https://iquilezles.org/articles/distfunctions2d/)); Thomas Porter & Tom Duff (*Compositing Digital Images*, SIGGRAPH 1984) | `MIT` / Public domain (Oklab) / `MIT` (Inigo Quilez) |
| `silver_text` | SFNT/OpenType Font Parsing, BiDi Ordering (UAX #9), JIS X 4051 Kinsoku & Shelf Glyph Atlas | Microsoft / Apple (OpenType / SFNT spec); Unicode Consortium (UAX #9 BiDi); W3C JLREQ / JIS X 4051; Jukka Jylänki (*A Thousand Ways to Pack the Bin*, 2010) | Public specifications / paper |
| `silver_markdown` | Markdown parsing and layout | John MacFarlane and contributors, GitHub | [CommonMark 0.31.2](https://spec.commonmark.org/0.31.2/) and [GFM](https://github.github.com/gfm/) specifications |
| `silver_svg` | SVG path, paint and transform handling | W3C SVG Working Group | [SVG 2](https://www.w3.org/TR/SVG2/) |
| `silver_vterm` | Streaming terminal state machine and control sequences | Paul Williams, *A parser for DEC's ANSI-compatible video terminals*, Digital Equipment Corporation, Thomas E. Dickey and xterm contributors | [VT100 manual](https://vt100.net/docs/vt100-ug/) and [XTerm Control Sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) |
| `silver_widgets` | Widget roles and keyboard interaction | W3C Accessible Rich Internet Applications Working Group | [WAI-ARIA Authoring Practices](https://www.w3.org/WAI/ARIA/apg/) |
| `silver_window` | Native Wayland surfaces, input, services and accessibility | Kristian Høgsberg and Wayland contributors, xkbcommon, Pango, Cairo, libportal and ATK contributors | [Wayland protocols](https://wayland.freedesktop.org/) and system libraries |

### Silver Studio and demos

Silver packages and demos are copyright (c) 2026 Finlifin and use the repository [MPL-2.0 license](LICENSE). Third-party data and programs retain their own notices.

[Studio](demos/silver/studio/) can launch the user's [OpenSSH](https://www.openssh.com/) or [PuTTY Plink](https://www.chiark.greenend.org.uk/~sgtatham/putty/) process. PuTTY's Windows console and Plink implementations informed the standard-handle compatibility work. Neither client is linked into Studio or supplied in its distribution. See [PuTTY's licence](https://www.chiark.greenend.org.uk/~sgtatham/putty/licence.html), [OpenSSH's licences](https://www.openssh.com/permit.html) and the [Studio distribution notice](demos/silver/studio/NOTICE.txt).

The [comparison harnesses](demos/silver/silver_bench/) use Qt and GTK as separate benchmark programs. The [media player](demos/silver/player/) uses FFmpeg, VA-API and PulseAudio system libraries. These are separate from Studio.

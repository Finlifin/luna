# Third-Party Notices, Attributions, and Algorithm Origins

This repository (**Flurry & Luna**) is licensed under the **Mozilla Public License Version 2.0 (MPL-2.0)**; see [LICENSE](LICENSE).

Flurry's compiler, standard library, and infrastructure packages stand on decades of open research, open standards, and open-source engineering. This document records:

1. **Bundled Upstream Licenses & Direct Specification / C-ABI Bindings** where upstream license texts or copyright notices apply directly.
2. **Third-Party Rust Crates** used to build the `luna` compiler.
3. **Clean-Room Implementations of Published Algorithms, Papers, RFCs, and Reference Designs** across `compiler/`, `compiler-neo/`, `library/`, `packages/`, and `tests/grand_challenge/`, crediting the original authors and noting upstream reference licenses where relevant.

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
| [`packages/hardware_kit`](packages/hardware_kit/README.md) | Processor defaults, aliases, feature implications, selected instruction costs and dispatch widths adapted from [LLVM 21.1.8](https://github.com/llvm/llvm-project/tree/llvmorg-21.1.8/llvm/lib/Target) via TableGen and llvm-mca. Independent GCC tuning observations are documented in the package. | `Apache-2.0 WITH LLVM-exception` (LLVM model data) | [packages/hardware_kit/LICENSE-LLVM](packages/hardware_kit/LICENSE-LLVM) |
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

---

## 6. Grand Challenge Benchmark Suite (`tests/grand_challenge/`)

The Grand Challenge suite under [`tests/grand_challenge/`](tests/grand_challenge/) contains clean-room Flurry implementations of 147 data structures (`DS-01`–`DS-50`) and algorithms (`ALG-001`–`ALG-035`, `ALG-039`–`ALG-100`; `ALG-036`–`ALG-038` are not yet wired). All implementations are written from scratch in Flurry based on the published papers, standards, and reference specifications below.

The shared harness ([`gc_harness`](tests/grand_challenge/gc_harness/)) uses BLAKE3 (credited under `crypto_hash`), Xoshiro256++ (credited under `prng`), and stateful property-test shrinking inspired by QuickCheck (Koen Claessen & John Hughes, ICFP 2000) and Delta Debugging (Andreas Zeller & Ralf Hildebrandt, *IEEE TSE* 2002). Independent offline test vectors and golden digests in [`tests/grand_challenge/`](tests/grand_challenge/) were cross-checked against external tools not linked into the Flurry binaries: `libblake3` (`CC0-1.0 OR Apache-2.0`), Python `cryptography` (`Apache-2.0 OR BSD-3-Clause`), OpenSSL (`Apache-2.0`), and `libargon2` (`CC0-1.0 OR Apache-2.0`).

### Dynamic Graphs & Dominator Trees (`gc_ds_graphs`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-01` | Link-Cut Tree (Dynamic Trees with Splay Trees) | Daniel D. Sleator & Robert Endre Tarjan (*A Data Structure for Dynamic Trees*, *JCSS* 1983; *Self-Adjusting Binary Search Trees*, *JACM* 1985) | Academic papers |
| `DS-02` | Self-Adjusting Top Tree | Stephen Alstrup, Jacob Holm, Kristian de Lichtenberg & Mikkel Thorup (*Maintaining Information in Fully Dynamic Trees with Top Trees*, *ACM TALG* 2005); Robert E. Tarjan & Renato F. Werneck (*Self-Adjusting Top Trees*, SODA 2005) | Academic papers |
| `DS-03` | HDLT Fully Dynamic Graph Connectivity | Jacob Holm, Kristian de Lichtenberg & Mikkel Thorup (*Poly-Logarithmic Deterministic Fully-Dynamic Algorithms for Connectivity, Minimum Spanning Tree, 2-Edge, and Biconnectivity*, *JACM* 2001) | Academic paper |
| `DS-04` | Euler Tour Tree | Monika Rauch Henzinger & Valerie King (*Randomized Fully Dynamic Graph Algorithms with Polylogarithmic Time per Operation*, *JACM* 1999); Robert Endre Tarjan (*Dynamic Trees as Search Trees via Euler Tours*, *Math. Program.* 1997) | Academic papers |
| `DS-05` | SPQR Triconnected Components Tree | John E. Hopcroft & Robert Endre Tarjan (*Dividing a Graph into Triconnected Components*, *SIAM J. Comput.* 1973); Giuseppe Di Battista & Roberto Tamassia (SPQR trees, *SIAM J. Comput.* 1996); Carsten Gutwenger & Petra Mutzel (*A Linear Time Implementation of SPQR-Trees*, GD 2000; Gutwenger dissertation, TU Dortmund 2010) | Academic papers / dissertation |
| `DS-06` | Gomory–Hu Cut-Equivalent Tree (Gusfield Construction) | Ralph E. Gomory & Te C. Hu (*Multi-Terminal Network Flows*, *J. SIAM* 1961); Dan Gusfield (*Very Simple Methods for All Pairs Network Flow Analysis*, *SIAM J. Comput.* 1990) | Academic papers |
| `DS-07` | Dynamic Heavy-Light Decomposition with Splay Light Subtrees | Daniel D. Sleator & Robert Endre Tarjan (*A Data Structure for Dynamic Trees*, *JCSS* 1983) | Academic paper |
| `DS-08` | Incremental Dominator Tree & DJ-Graph | Vugranam C. Sreedhar, Guang R. Gao & Yong-Fong Lee (*A New Framework for Exhaustive and Incremental Data Flow Analysis Using DJ Graphs*, PLDI 1996; *Incremental Computation of Dominator Trees*, *ACM TOPLAS* 1997) | Academic papers |

### Priority Queues & Ordered Sets (`gc_ds_heaps_tries`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-09` | Brodal Worst-Case Optimal Mergeable Priority Queue | Gerth Stølting Brodal (*Worst-Case Efficient Priority Queues*, SODA 1996) | Academic paper |
| `DS-10` | Strict Fibonacci Heap | Gerth Stølting Brodal, George Lagogiannis & Robert Endre Tarjan (*Strict Fibonacci Heaps*, STOC 2012 / *ACM TALG* 2025) | Academic paper |
| `DS-11` | 64-bit van Emde Boas Tree & Y-Fast Trie | Peter van Emde Boas (*Preserving Order in a Forest in Less Than Logarithmic Time*, FOCS 1975); Dan E. Willard (*Log-Logarithmic Worst-Case Range Queries Are Possible in Space Θ(N)*, *IPL* 1983) | Academic papers |
| `DS-12` | Static Fusion Tree | Michael L. Fredman & Dan E. Willard (*Surpassing the Information Theoretic Bound with Fusion Trees*, *JCSS* 1993) | Academic paper |
| `DS-13` | Cache-Oblivious Packed-Memory Array & van Emde Boas Tree Layout | Alon Itai, Alan G. Konheim & Michael Rodeh (*A Sparse Table Implementation of Priority Queues*, ICALP 1981); Michael A. Bender, Erik D. Demaine & Martin Farach-Colton (*Cache-Oblivious B-Trees*, FOCS 2000 / *SIAM J. Comput.* 2005); Harald Prokop (MIT thesis, 1999) | Academic papers |
| `DS-14` | Adaptive Radix Tree (ART: Node4/16/48/256) | Viktor Leis, Alfons Kemper & Thomas Neumann (*The Adaptive Radix Tree: ARTful Indexing for Main-Memory Databases*, ICDE 2013) | Academic paper |
| `DS-15` | Piecewise Geometric Model (PGM) Learned Index | Paolo Ferragina & Giorgio Vinciguerra (*The PGM-Index: A Fully-Dynamic Compressed Learned Index with Provable Worst-Case Bounds*, *PVLDB* 2020); A. M. Andrew (monotone chain convex hull, *IPL* 1979) | Academic papers |

### Persistent Data Structures (`gc_ds_persistent`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-16` | Confluently Persistent Catenable Deque | Haim Kaplan & Robert Endre Tarjan (*Purely Functional, Real-Time Deques with Catenation*, *JACM* 1999); Laurent Viennot et al. (formalized Kaplan–Tarjan deque analysis, *LMCS*) | Academic papers |
| `DS-17` | Hinze–Paterson 2-3 Finger Tree | Ralf Hinze & Ross Paterson (*Finger Trees: A Simple General-Purpose Data Structure*, *JFP* 2006) | Academic paper |
| `DS-18` | Persistent Fractional Cascading 2D/3D Layered Range Tree | Bernard Chazelle & Leonidas J. Guibas (*Fractional Cascading: I. A Data Structuring Technique*, *Algorithmica* 1986); Jon Louis Bentley (*Decomposable Searching Problems*, *IPL* 1979); James R. Driscoll et al. (path-copying persistence, *JCSS* 1989) | Academic papers |
| `DS-19` | Fully Retroactive Priority Queue (Time Bridges) | Erik D. Demaine, John Iacono & Stefan Langerman (*Retroactive Data Structures*, SODA 2004 / *ACM TALG* 2007) | Academic paper |
| `DS-20` | Persistent Implicit Treap with Lazy Reversal & Self-Catenation | Cecilia R. Aragon & Raimund G. Seidel (*Randomized Search Trees*, FOCS 1989 / *Algorithmica* 1996); James R. Driscoll et al. (path-copying persistence, *JCSS* 1989) | Academic papers |
| `DS-21` | Versioned Graph with O(1) Checkpoint Rollback | James R. Driscoll, Neil Sarnak, Daniel D. Sleator & Robert Endre Tarjan (*Making Data Structures Persistent*, *JCSS* 1989) | Academic paper |
| `DS-22` | Compressed Hash-Array Mapped Prefix-Tree (CHAMP) | Michael J. Steindorfer & Jurgen J. Vinju (*Optimizing Hash-Array Mapped Tries for Fast and Lean Immutable JVM Collections*, OOPSLA 2015); Phil Bagwell (HAMT, 2001) | Academic papers |

### Succinct Indexes & String Structures (`gc_ds_succinct_text`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-23` | Wavelet Matrix | Francisco Claude, Gonzalo Navarro & Alberto Ordóñez (*The Wavelet Matrix: An Efficient Wavelet Tree for Large Alphabets*, SPIRE 2012 / *Information Systems* 2015) | Academic paper |
| `DS-24` | Run-Length Compressed FM-Index | Paolo Ferragina & Giovanni Manzini (*Opportunistic Data Structures with Applications*, FOCS 2000; *Indexing Compressed Text*, *JACM* 2005); Veli Mäkinen & Gonzalo Navarro (RLFM-index, *JDA* 2005) | Academic papers |
| `DS-25` | Move Structure for Run-Length BWT LF-Mapping | Takaaki Nishimoto & Yasuo Tabei (*Optimal-Time Queries on BWT-runs Compressed Indexes*, ICALP 2021); Travis Gagie, Gonzalo Navarro & Nicola Prezza (*r*-index, *JACM* 2020) | Academic papers |
| `DS-26` | Ukkonen Online Suffix Tree & ±1 RMQ LCA | Esko Ukkonen (*On-Line Construction of Suffix Trees*, *Algorithmica* 1995); Michael A. Bender & Martin Farach-Colton (*The LCA Problem Revisited*, LATIN 2000) | Academic papers |
| `DS-27` | Generalized Suffix Automaton with Dynamic Link-Cut Counts | Anselm Blumer, Janet Blumer, David Haussler, Andrzej Ehrenfeucht, M. T. Chen & Joel Seiferas (*The Smallest Automaton Recognizing the Subwords of a Text*, *TCS* 1985); Daniel D. Sleator & Robert Endre Tarjan (Link-Cut Tree, *JCSS* 1983) | Academic papers |
| `DS-28` | Eertree (Palindromic Tree with Series Links) | Mikhail Rubinchik & Arseny M. Shur (*EERTREE: An Efficient Data Structure for Processing Palindromes in Strings*, IWOCA 2015 / *European J. Combinatorics* 2018) | Academic paper |
| `DS-29` | RRR Compressed Bitvector + LOUDS / DFUDS Succinct Trees | Rajeev Raman, Venkatesh Raman & S. Srinivasa Rao (*Succinct Indexable Dictionaries with Applications to Encoding k-ary Trees, Prefix Sums and Multisets*, SODA 2002 / *ACM TALG* 2007); Guy Jacobson (LOUDS, FOCS 1989); David Benoit et al. (DFUDS, *Algorithmica* 2005) | Academic papers |
| `DS-30` | Partitioned Elias–Fano Inverted Index | Peter Elias (*Efficient Storage and Retrieval by Content and Address of Static Files*, *JACM* 1974); Robert M. Fano (1971); Giuseppe Ottaviano & Rossano Venturini (*Partitioned Elias–Fano Indexes*, SIGIR 2014) | Academic papers |

### Spatial, Geometry & Range Structures (`gc_ds_spatial`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-31` | Guibas–Stolfi Quad-Edge Planar Subdivision | Leonidas J. Guibas & Jorge Stolfi (*Primitives for the Manipulation of General Subdivisions and the Computation of Voronoi Diagrams*, *ACM TOG* 1985) | Academic paper |
| `DS-32` | Kirkpatrick Hierarchical Planar Point Location DAG | David G. Kirkpatrick (*Optimal Search in Planar Subdivisions*, *SIAM J. Comput.* 1983) | Academic paper |
| `DS-33` | Exact Quadratic Kinetic Tournament / Priority Queue | Julien Basch, Leonidas J. Guibas & John Hershberger (*Data Structures for Mobile Data*, SODA 1997 / *J. Algorithms* 1999) | Academic paper |
| `DS-34` | R*-Tree & Hilbert Packed R-Tree | Norbert Beckmann, Hans-Peter Kriegel, Ralf Schneider & Bernhard Seeger (*The R\*-Tree: An Efficient and Robust Access Method for Points and Rectangles*, SIGMOD 1990); Ibrahim Kamel & Christos Faloutsos (*Hilbert R-Tree*, VLDB 1994); Gisli R. Hjaltason & Hanan Samet (incremental k-NN, *ACM TODS* 1999) | Academic papers |
| `DS-35` | Segment Tree Beats with Historical Extrema | Shengyu Ji (*Segment Tree Beats*, IOI China National Team Paper 2016) | Technical paper |
| `DS-36` | Wide SIMD BVH4 / BVH8 with SAH Binning & Treelet Rotations | Ingo Wald (*On Fast Construction of SAH-Based Bounding Volume Hierarchies*, IEEE RT 2007); Henri Dammertz, Johannes Hanika & Alexander Keller (*Shallow Bounding Volume Hierarchies for Fast SIMD Ray Tracing*, *CGF* 2008); Andrew Kensler (*Tree Rotations for Improving Bounding Volume Hierarchies*, IEEE RT 2008) | Academic papers |
| `DS-37` | Persistent Li Chao Tree & Fully Dynamic 2D Convex Hull | Chao Li (Li Chao segment tree); Mark H. Overmars & Jan van Leeuwen (*Maintenance of Configurations in the Plane*, *JCSS* 1981) | Academic paper / classic structure |

### Concurrent & Lock-Free Data Structures (`gc_ds_concurrent`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-38` | 3-Epoch Reclamation (EBR) & Hazard Pointers | Keir Fraser (*Practical Lock-Freedom*, PhD thesis, Cambridge 2004); Maged M. Michael (*Hazard Pointers: Safe Memory Reclamation for Lock-Free Objects*, *IEEE TPDS* 2004) | Academic papers / thesis |
| `DS-39` | Lock-Free Multi-Level Skip List | William Pugh (*Skip Lists: A Probabilistic Alternative to Balanced Trees*, *CACM* 1990); Keir Fraser (PhD thesis, 2004); Maurice Herlihy & Nir Shavit (*The Art of Multiprocessor Programming*, 2008) | Academic / textbook |
| `DS-40` | Lock-Free Two-Level Bw-Tree | Justin J. Levandoski, David B. Lomet & Sudipta Sengupta (*The Bw-Tree: A B-Tree for New Hardware Platforms*, ICDE 2013) | Academic paper |
| `DS-41` | Kogan–Petrank Wait-Free MPMC Queue | Alex Kogan & Erez Petrank (*A Methodology for Creating Fast Wait-Free Data Structures*, PPoPP 2012; *Wait-Free Queues with Multiple Enqueuers and Dequeuers*, PPoPP 2011); Maged M. Michael & Michael L. Scott (PODC 1996) | Academic papers |
| `DS-42` | Chase–Lev Work-Stealing Deque & Morrison–Afek LCRQ | David Chase & Yossi Lev (*Dynamic Circular Work-Stealing Deque*, SPAA 2005); Nhat Minh Lê et al. (*Correct and Efficient Work-Stealing for Weak Memory Models*, PPoPP 2013); Adam Morrison & Yehuda Afek (*Fast Concurrent Queues for x86 Processors*, PPoPP 2013) | Academic papers |
| `DS-43` | Split-Ordered Lock-Free Extensible Hash Table | Ori Shalev & Nir Shavit (*Split-Ordered Lists: Lock-Free Extensible Hash Tables*, PODC 2003 / *JACM* 2006) | Academic paper |
| `DS-44` | Seqlock & Left-Right Wait-Free-Read Double-Buffered Container | Christoph Lameter / Linux kernel `seqlock`; Pedro Ramalhete & Andreia Correia (*Left-Right: A Concurrency Control Technique with Wait-Free Population Oblivious Reads*, 2013/2015) | Academic paper / public design |

### Storage, Probabilistic & Logic Structures (`gc_ds_storage_logic`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `DS-45` | Message-Buffered Bε-Tree | Gerth Stølting Brodal & Rolf Fagerberg (*Lower Bounds for External Memory Dictionaries*, SODA 2003); Michael A. Bender et al. (*An Introduction to Bε-Trees and Write-Optimization*, *;login:* 2015) | Academic papers |
| `DS-46` | Rank-and-Select Counting Quotient Filter (CQF) | Prashant Pandey, Michael A. Bender, Rob Johnson & Rob Patro (*A General-Purpose Counting Filter: Making Every Bit Count*, SIGMOD 2017) | Academic paper |
| `DS-47` | BinaryFuse8, Xor16 & RecSplit Minimal Perfect Hashing | Thomas Mueller Graf & Daniel Lemire (*Xor Filters*, *ACM JEA* 2020; *Binary Fuse Filters*, *ACM JEA* 2022); Emmanuel Esposito, Thomas Mueller Graf & Sebastiano Vigna (*RecSplit: Minimal Perfect Hashing via Recursive Splitting*, ALENEX 2020) | Academic papers |
| `DS-48` | ROBDD & Zero-Suppressed BDD (ZDD) with Rudell Sifting | Randal E. Bryant (*Graph-Based Algorithms for Boolean Function Manipulation*, *IEEE Trans. Comput.* 1986); Shin-ichi Minato (*Zero-Suppressed BDDs for Set Manipulation in Combinatorial Problems*, DAC 1993); Richard Rudell (*Dynamic Variable Ordering for Ordered Binary Decision Diagrams*, ICCAD 1993) | Academic papers |
| `DS-49` | Slotted E-Graph with Rollback Congruence Closure | Rudi Schneider, Marcus Rossel, Amir Shaikhha, Andrés Goens, Thomas Kœhler & Michel Steuwer (*Slotted E-Graphs: First-Class Support for (Bound) Variables in E-Graphs*, EGRAPHS 2024 / PLDI 2025) | Academic paper |
| `DS-50` | Semi-Naive Datalog Engine & Leapfrog Triejoin | François Bancilhon (*Naive Evaluation of Recursively Defined Relations*, 1985); Todd L. Veldhuizen (*Leapfrog Triejoin: A Simple, Worst-Case Optimal Join Algorithm*, ICDT 2014); Albert Atserias, Martin Grohe & Dániel Marx (AGM bound, FOCS 2008 / *SIAM J. Comput.* 2013) | Academic papers |

### Graph & Network Flow Algorithms (`gc_alg_graph_flow`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-001` | Highest-Label Push-Relabel Maximum Flow | Andrew V. Goldberg & Robert Endre Tarjan (*A New Approach to the Maximum-Flow Problem*, *JACM* 1988); Boris V. Cherkassky & Andrew V. Goldberg (*On Implementing the Push-Relabel Method for the Maximum Flow Problem*, *Algorithmica* 1997) | Academic papers |
| `ALG-002` | Cost-Scaling Push-Relabel Minimum-Cost Flow | Andrew V. Goldberg & Robert Endre Tarjan (*Finding Minimum-Cost Circulations by Successive Approximation*, *Math. Oper. Res.* 1990); Andrew V. Goldberg (*An Efficient Implementation of a Scaling Minimum-Cost Flow Algorithm*, *J. Algorithms* 1997) | Academic papers |
| `ALG-003` | Strongly Feasible Tree-Basis Network Simplex | George B. Dantzig (1951); William H. Cunningham (*A Network Simplex Method*, *Math. Program.* 1976); Ravindra K. Ahuja, Thomas L. Magnanti & James B. Orlin (*Network Flows*, 1993) | Academic / textbook |
| `ALG-004` | Edmonds Blossom Maximum Cardinality Matching | Jack Edmonds (*Paths, Trees, and Flowers*, *Canad. J. Math.* 1965) | Academic paper |
| `ALG-005` | Edmonds / Gabow Primal–Dual Weighted General Graph Matching | Jack Edmonds (*Maximum Matching and a Polyhedron with 0,1-Vertices*, *J. Res. NBS* 1965); Harold N. Gabow (*Implementation of Algorithms for Maximum Matching on Nonbipartite Graphs*, PhD thesis, Stanford 1973 / *JACM* 1976) | Academic papers / thesis |
| `ALG-006` | Weighted Matroid Intersection (Exchange Graph Augmentation) | Eugene L. Lawler (*Matroid Intersection Algorithms*, *Math. Program.* 1975); Jack Edmonds (*Submodular Functions, Matroids, and Certain Polyhedra*, 1970); Alexander Schrijver (*Combinatorial Optimization*, 2003) | Academic / textbook |
| `ALG-007` | Lengauer–Tarjan Dominator Tree & Irreducible CFG Node Splitting | Thomas Lengauer & Robert Endre Tarjan (*A Fast Algorithm for Finding Dominators in a Flowgraph*, *ACM TOPLAS* 1979); Vugranam C. Sreedhar, Guang R. Gao & Yong-Fong Lee (DJ-graph loop reduction, *ACM TOPLAS* 1996); Johan Janssen & Henk Corporaal (*Making Graphs Reducible with Controlled Node Splitting*, *ACM TOPLAS* 1997) | Academic papers |
| `ALG-008` | Stoer–Wagner Undirected & Hao–Orlin Directed Global Minimum Cut | Mechthild Stoer & Frank Wagner (*A Simple Min-Cut Algorithm*, *JACM* 1997); Jianxiu Hao & James B. Orlin (*A Faster Algorithm for Finding the Minimum Cut in a Directed Graph*, *J. Algorithms* 1994) | Academic papers |
| `ALG-009` | Eppstein *k* Shortest Walks | David Eppstein (*Finding the k Shortest Paths*, FOCS 1994 / *SIAM J. Comput.* 1998) | Academic paper |
| `ALG-010` | Boyer–Myrvold Linear-Time Planarity Testing & Kuratowski Extraction | John M. Boyer & Wendy J. Myrvold (*On the Cutting Edge: Simplified O(n) Planarity by Edge Addition*, *J. Graph Algorithms Appl.* 2004); Kazimierz Kuratowski (1930) | Academic papers |

### String & Compression-Transform Algorithms (`gc_alg_strings`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-011` | SA-IS Linear-Time Suffix Array Construction | Ge Nong, Sen Zhang & Wai Hong Chan (*Two Efficient Algorithms for Linear Time Suffix Array Construction*, *IEEE Trans. Comput.* 2011; DCC 2009) | Academic paper |
| `ALG-012` | Kasai LCP & Fischer–Heun ±1 RMQ | Toru Kasai, Gunho Lee, Hiroki Arimura, Setsuo Arikawa & Kunsoo Park (*Linear-Time Longest-Common-Prefix Computation in Suffix Arrays and Its Applications*, CPM 2001); Johannes Fischer & Volker Heun (*Space-Efficient Preprocessing Schemes for Range Minimum Queries on Static Arrays*, *SIAM J. Comput.* 2011) | Academic papers |
| `ALG-013` | Linear-Time Maximal Repetitions (Runs) Enumeration | Hideo Bannai, Tomohiro I, Shunsuke Inenaga, Yuto Nakashima, Masayuki Takeda & Kazuya Tsuruta (*The "Runs" Theorem*, SODA 2015 / *SIAM J. Comput.* 2017); Roman Kolpakov & Gregory Kucherov (FOCS 1999) | Academic papers |
| `ALG-014` | Duval Lyndon Factorization & Bidirectional Lyndon Array | Jean-Pierre Duval (*Factorizing Words over an Ordered Alphabet*, *J. Algorithms* 1983); Frantisek Franek, A. S. M. Sohidull Islam, M. Sohel Rahman & William F. Smyth (Lyndon arrays, PSC 2016); Hideo Bannai et al. (SODA 2015) | Academic papers |
| `ALG-015` | Dynamic Binary-Grouped Online Aho–Corasick & Static DFA | Alfred V. Aho & Margaret J. Corasick (*Efficient String Matching: An Aid to Bibliographic Search*, *CACM* 1975); Jon Louis Bentley & James B. Saxe (*Decomposable Searching Problems I: Static-to-Dynamic Transformation*, *J. Algorithms* 1980) | Academic papers |
| `ALG-016` | Myers Bit-Parallel Edit Distance & Approximate Substring Search | Gene Myers (*A Fast Bit-Vector Algorithm for Approximate String Matching Based on Dynamic Programming*, *JACM* 1999); Robert A. Wagner & Michael J. Fischer (*JACM* 1974) | Academic papers |
| `ALG-017` | Suffix-Driven LPF & Minimum-Factor Optimal LZ77 Parsing | Jacob Ziv & Abraham Lempel (LZ77, *IEEE Trans. Inf. Theory* 1977); Maxime Crochemore & Lucian Ilie (*Computing Longest Previous Factor in Linear Time and Applications*, *IPL* 2008); Alberto Apostolico & Stefano Lonardi / Maxime Crochemore et al. (optimal LZ77 parsing) | Academic papers |
| `ALG-018` | Block-Streaming BWT + Move-to-Front + RLE0 Pipeline | Michael Burrows & David J. Wheeler (*A Block-Sorting Lossless Data Compression Algorithm*, DEC SRC TR 124, 1994); Jon Louis Bentley, Daniel D. Sleator, Robert Endre Tarjan & Victor K. Wei (MTF, *CACM* 1986); Peter M. Fenwick (Fenwick tree, *SPE* 1994) | Academic papers / TR |
| `ALG-019` | Larsson–Moffat Re-Pair Grammar Compression & Compressed Fingerprint Queries | N. Jesper Larsson & Alistair Moffat (*Off-Line Dictionary-Based Compression*, *Proc. IEEE* 2000; DCC 1999); Richard M. Karp & Michael O. Rabin (polynomial rolling hash, *IBM J. R&D* 1987) | Academic papers |
| `ALG-020` | Minimum Palindromic Factorization & Parity Counting via Series Links | Gabriele Fici, Travis Gagie, Juha Kärkkäinen & Dominik Kempa (*A Subquadratic Algorithm for Minimum Palindromic Factorization*, *JDA* 2014); Tomohiro I, Shiho Sugimoto, Shunsuke Inenaga, Hideo Bannai & Masayuki Takeda (CPM 2014); Mikhail Rubinchik & Arseny M. Shur (Eertree series links, 2015/2018) | Academic papers |

### Computational Geometry (`gc_alg_geometry`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-021` | Fortune Sweep-Line Planar Voronoi Diagram | Steven Fortune (*A Sweepline Algorithm for Voronoi Diagrams*, SoCG 1986 / *Algorithmica* 1987) | Academic paper |
| `ALG-022` | Adaptive-Predicate Delaunay Triangulation | Leonidas J. Guibas & Jorge Stolfi (divide-and-conquer Delaunay, *ACM TOG* 1985); Charles L. Lawson (edge-flip triangulation, 1977); Jonathan Richard Shewchuk (*Adaptive Precision Floating-Point Arithmetic and Fast Robust Geometric Predicates*, *DCG* 1997) | Academic papers |
| `ALG-023` | Bentley–Ottmann Sweep-Line Segment Intersections | Jon Louis Bentley & Thomas A. Ottmann (*Algorithms for Reporting and Counting Geometric Intersections*, *IEEE Trans. Comput.* 1979); Mark de Berg et al. (*Computational Geometry*, 3rd ed., 2008) | Academic / textbook |
| `ALG-024` | Conflict-Graph Randomized Incremental 3D Convex Hull | Kenneth L. Clarkson & Peter W. Shor (*Applications of Random Sampling in Computational Geometry, II*, *DCG* 1989); Mark de Berg et al. (*Computational Geometry*, 3rd ed., 2008) | Academic / textbook |
| `ALG-025` | Multi-Ring Polygon Trapezoidalization & Monotone Triangulation | Michael R. Garey, David S. Johnson, Franco P. Preparata & Robert Endre Tarjan (*Triangulating a Simple Polygon*, *IPL* 1978); Mark de Berg et al. (*Computational Geometry*, 3rd ed., 2008) | Academic / textbook |
| `ALG-026` | Exact Multi-Ring Polygon Boolean Clipping | Bala R. Vatti (*A Generic Solution to Polygon Clipping*, *CACM* 1992); Günther Greiner & Kai Hormann (*Efficient Clipping of Arbitrary Polygons*, *ACM TOG* 1998); Francisco Martínez et al. (sweep-line exact clipping, *Comput. Geosci.* 2009) | Academic papers |
| `ALG-027` | 3D GJK Distance & Expanding Polytope Algorithm (EPA) | Elmer G. Gilbert, Daniel W. Johnson & S. Sathiya Keerthi (*A Fast Procedure for Computing the Distance Between Complex Objects in Three-Dimensional Space*, *IEEE J. Robot. Autom.* 1988); Gino van den Bergen (*Proximity Queries and Penetration Depth Computation on 3D Game Objects*, GDC 2001 / *Collision Detection in Interactive 3D Environments*, 2004) | Academic papers / book |
| `ALG-028` | High-Dimensional Welzl Miniball & 2D Rotating Calipers | Emo Welzl (*Smallest Enclosing Disks (Balls and Ellipsoids)*, LNCS 555, 1991); Bernd Gärtner (*Fast and Robust Smallest Enclosing Balls*, ESA 1999); Godfried T. Toussaint (*Solving Geometric Problems with the Rotating Calipers*, IEEE MELECON 1983) | Academic papers |
| `ALG-029` | Exact O(n log n) Directed Half-Plane Intersection | Franco P. Preparata & Michael I. Shamos (*Computational Geometry: An Introduction*, 1985); Zhu Binhai / classic deque half-plane intersection | Textbook / classic algorithm |
| `ALG-030` | Garland–Heckbert Quadric Error Metric Mesh Simplification | Michael Garland & Paul S. Heckbert (*Surface Simplification Using Quadric Error Metrics*, SIGGRAPH 1997) | Academic paper |

### Computer Algebra & Exact Number Theory (`gc_alg_algebra`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-031` | Three-Modulus Montgomery NTT & Garner CRT Exact Convolution | James W. Cooley & John W. Tukey (FFT, 1965); John M. Pollard (NTT, *Math. Comp.* 1971); Peter L. Montgomery (*Modular Multiplication Without Trial Division*, *Math. Comp.* 1985); Harvey L. Garner (CRT mixed-radix reconstruction, 1959) | Academic papers |
| `ALG-032` | Formal Power Series Newton Iteration & Transposed Middle-Product Multipoint Evaluation | Richard P. Brent & H. T. Kung (*Fast Algorithms for Manipulating Formal Power Series*, *JACM* 1978); Alin Bostan, Grégoire Lecerf & Éric Schost (*Tellegen's Principle into Practice*, ISSAC 2003) | Academic papers |
| `ALG-033` | Berlekamp–Massey Linear Recurrence & Bostan–Mori N-th Term | Elwyn R. Berlekamp (*Algebraic Coding Theory*, 1968); James L. Massey (*Shift-Register Synthesis and BCH Decoding*, *IEEE Trans. Inf. Theory* 1969); Alin Bostan & Ryuhei Mori (*A Simple and Fast Algorithm for Computing the N-th Term of a Linearly Recurrent Sequence*, SOSA 2021) | Academic papers |
| `ALG-034` | Cantor–Zassenhaus Finite-Field Polynomial Factorization | David G. Cantor & Hans Zassenhaus (*A New Algorithm for Factoring Polynomials over Finite Fields*, *Math. Comp.* 1981); Joachim von zur Gathen & Jürgen Gerhard (*Modern Computer Algebra*) | Academic paper / textbook |
| `ALG-035` | Buchberger Criteria & F4 Sparse Linear-Algebra Gröbner Bases | Bruno Buchberger (PhD thesis, Innsbruck 1965; *A Criterion for Detecting Unnecessary Reductions*, EUROSAM 1979); Jean-Charles Faugère (*A New Efficient Algorithm for Computing Gröbner Bases (F4)*, *J. Pure Appl. Algebra* 1999) | Academic papers |
| `ALG-039` | Bareiss Fraction-Free Elimination & Hermite / Smith Normal Forms | Erwin H. Bareiss (*Sylvester's Identity and Multistep Integer-Preserving Gaussian Elimination*, *Math. Comp.* 1968); Charles Hermite (1851); Henry John Stephen Smith (1861); Henri Cohen (*A Course in Computational Algebraic Number Theory*, 1993) | Academic papers / textbook |
| `ALG-040` | Sturm Sequences & Vincent–Collins–Akritas Real Root Isolation | Jacques Charles François Sturm (1829); George E. Collins & Alkiviadis G. Akritas (*Polynomial Real Root Isolation Using Descartes' Rule of Signs*, SYMSAC 1976) | Academic papers |

### Scientific Computing & Continuous Optimization (`gc_alg_scientific`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-041` | Real Hessenberg Reduction & Francis Implicit Double-Shift QR | John G. F. Francis (*The QR Transformation, Part I & II*, *Computer J.* 1961–1962); Alston S. Householder (1958); Gene H. Golub & Charles F. Van Loan (*Matrix Computations*) | Academic papers / textbook |
| `ALG-042` | Golub–Kahan Bidiagonalization & Demmel–Kahan Zero-Shift SVD | Gene H. Golub & William Kahan (*Calculating the Singular Values and Pseudo-Inverse of a Matrix*, *J. SIAM Numer. Anal.* 1965); Gene H. Golub & Christian Reinsch (*Numer. Math.* 1970); James Demmel & William Kahan (*Accurate Singular Values of Bidiagonal Matrices*, *SIAM J. Sci. Stat. Comput.* 1990) | Academic papers |
| `ALG-043` | Register-Blocked SIMD GEMM & Blocked Cholesky / LU / WY Householder QR | Kazushige Goto & Robert A. van de Geijn (*Anatomy of High-Performance Matrix Multiplication*, *ACM TOMS* 2008); Robert Schreiber & Charles F. Van Loan (*A Storage-Efficient WY Representation for Products of Householder Transformations*, *SIAM J. Sci. Stat. Comput.* 1989) | Academic papers |
| `ALG-044` | Quotient-Graph Approximate Minimum Degree (AMD) & Supernodal Cholesky | Patrick R. Amestoy, Timothy A. Davis & Iain S. Duff (*An Approximate Minimum Degree Ordering Algorithm*, *SIAM J. Matrix Anal. Appl.* 1996); Alan George & Joseph W. H. Liu (quotient graphs / elimination trees, 1981–1990); Timothy A. Davis (*Direct Methods for Sparse Linear Systems*, 2006) | Academic papers / textbook |
| `ALG-045` | IC(0) Preconditioned Conjugate Gradient & Restarted GMRES(m) | Magnus R. Hestenes & Eduard Stiefel (CG, 1952); J. A. Meijerink & Henk A. van der Vorst (IC(0), *Math. Comp.* 1977); Youcef Saad & Martin H. Schultz (*GMRES: A Generalized Minimal Residual Algorithm*, *SIAM J. Sci. Stat. Comput.* 1986) | Academic papers |
| `ALG-046` | Bluestein Chirp-Z Arbitrary-Length FFT & 2D DCT-II/III | Leo I. Bluestein (*A Linear Filtering Approach to the Computation of Discrete Fourier Transform*, *IEEE Trans. Audio Electroacoust.* 1970); Nasir Ahmed, T. Natarajan & K. R. Rao (*Discrete Cosine Transform*, *IEEE Trans. Comput.* 1974); John Makhoul (FFT-based DCT, *IEEE Trans. ASSP* 1980) | Academic papers |
| `ALG-047` | Dormand–Prince DOPRI5(4) & L-Stable Rosenbrock ROS2 ODE Integrators | J. R. Dormand & P. J. Prince (*A Family of Embedded Runge-Kutta Formulae*, *J. Comput. Appl. Math.* 1980); J. G. Verwer, E. J. Spee, J. G. Blom & W. Hundsdorfer (*A Second-Order Rosenbrock Method Applied to Photochemical Dispersion Problems*, *SIAM J. Sci. Comput.* 1999); Ernst Hairer & Gerhard Wanner (*Solving Ordinary Differential Equations I & II*) | Academic papers / textbook |
| `ALG-048` | Two-Phase Revised Simplex with Steepest-Edge & Bland's Rule | George B. Dantzig (revised simplex, 1953); J. J. Forrest & Donald Goldfarb (*Steepest-Edge Simplex Algorithms for Linear Programming*, *Math. Program.* 1992); Robert G. Bland (*New Finite Pivoting Rules for the Simplex Method*, *Math. Oper. Res.* 1977) | Academic papers |
| `ALG-049` | Mehrotra Predictor–Corrector Primal–Dual Interior-Point Method | Sanjay Mehrotra (*On the Implementation of a Primal-Dual Interior Point Method*, *SIAM J. Optim.* 1992); Stephen J. Wright (*Primal-Dual Interior-Point Methods*, 1997) | Academic paper / textbook |
| `ALG-050` | Box-Constrained L-BFGS-B with Moré–Thuente Line Search | Richard H. Byrd, Peihuang Lu, Jorge Nocedal & Ciyou Zhu (*A Limited Memory Algorithm for Bound Constrained Optimization*, *SIAM J. Sci. Comput.* 1995); Jorge J. Moré & David J. Thuente (*Line Search Algorithms with Guaranteed Sufficient Decrease*, *ACM TOMS* 1994) | Academic papers |

### Automated Reasoning, Model Checking & Constraint Solving (`gc_alg_reasoning`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-051` | CDCL SAT Solver with 1-UIP, VSIDS, Luby Restarts & RUP/DRAT Proof Replay | João Marques-Silva & Karem A. Sakallah (GRASP, 1996); Matthew W. Moskewicz et al. (Chaff, DAC 2001); Niklas Eén & Niklas Sörensson (MiniSat, SAT 2003); Knot Pipatsrisawat & Adnan Darwiche (phase saving, 2007); Michael Luby, Alistair Sinclair & David Zuckerman (1993); Nathan Wetzler, Marijn J. H. Heule & Warren A. Hunt Jr. (DRAT, SAT 2014) | Academic papers |
| `ALG-052` | Lazy DPLL(T) SMT with Undoable Congruence Closure | Robert Nieuwenhuis, Albert Oliveras & Cesare Tinelli (*Solving SAT and SAT Modulo Theories: From an Abstract Davis–Putnam–Logemann–Loveland Procedure to DPLL(T)*, *JACM* 2006); Peter J. Downey, Ravi Sethi & Robert Endre Tarjan (1980) | Academic papers |
| `ALG-053` | Incremental Linear Rational Arithmetic (LRA) Simplex SMT Theory | Bruno Dutertre & Leonardo de Moura (*A Fast Linear-Arithmetic Solver for DPLL(T)*, CAV 2006) | Academic paper |
| `ALG-054` | Bit-Vector SMT Solver with Known-Bits Propagation & Complemented AIG | Grigori Tseitin (1968); Andreas Kuehlmann, Viresh Paruthi, Florian Krohm & Malay K. Ganai (AIG structural hashing, *IEEE TCAD* 2002); Harishankar Vishwanathan et al. (known-bits abstract domain) | Academic papers |
| `ALG-055` | IC3 / Property-Directed Reachability (PDR) | Aaron R. Bradley (*SAT-Based Model Checking without Unrolling*, VMCAI 2011); Niklas Eén, Alan Mishchenko & Robert Brayton (*Efficient Implementation of Property Directed Reachability*, FMCAD 2011) | Academic papers |
| `ALG-056` | LTL-to-Generalized-Büchi Automaton & Nested DFS Model Checking | Rob Gerth, Doron Peled, Moshe Y. Vardi & Pierre Wolper (*Simple On-the-Fly Automatic Verification of Linear Temporal Logic*, PSTV 1995); Costas Courcoubetis, Moshe Y. Vardi, Pierre Wolper & Mihalis Yannakakis (*Memory-Efficient Algorithms for the Verification of Temporal Properties*, *FMSD* 1992); Stefan Schwoon & Javier Esparza (TACAS 2005) | Academic papers |
| `ALG-057` | Paige–Tarjan Bisimulation Partition Refinement & Hopcroft DFA Minimization | Robert Paige & Robert Endre Tarjan (*Three Partition Refinement Algorithms*, *SIAM J. Comput.* 1987); John E. Hopcroft (*An n log n Algorithm for Minimizing States in a Finite Automaton*, 1971) | Academic papers |
| `ALG-058` | Knuth–Bendix Completion with Lexicographic Path Ordering (LPO) | Donald E. Knuth & Peter B. Bendix (*Simple Word Problems in Universal Algebras*, 1970); Samuel Kamin & Jean-Jacques Lévy (LPO, 1980); Franz Baader & Tobias Nipkow (*Term Rewriting and All That*, 1998) | Academic papers / textbook |
| `ALG-059` | Rémy Level-Based Hindley–Milner Generalization & Open Row Inference | Didier Rémy (*Extension of ML Type System with a Sorted Equational Theory on Types*, INRIA RR 1766, 1992; *Type Inference for Records in a Natural Extension of ML*, 1994); Oleg Kiselyov (*How OCaml Type Checker Works — or What Polymorphism and Garbage Collection Have in Common*, 2013) | Academic papers / article |
| `ALG-060` | Dancing Links Exact Cover with Colors/Multiplicity (DLX/MCC) & AC-2001 CSP | Donald E. Knuth (*Dancing Links*, 2000; *TAOCP Vol. 4B*, §7.2.2.1); Christian Bessière & Jean-Charles Régin (*Refining the Basic Constraint Propagation Algorithm* / AC-2001, IJCAI 2001 / *AIJ* 2005) | Academic papers / textbook |

### Compiler Algorithms (`gc_alg_compilers`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-061` | Braun Online SSA Construction & Cytron Iterated Dominance-Frontier SSA | Matthias Braun, Sebastian Buchwald, Sebastian Hack, Roland Leißa, Christoph Mallon & Andreas Zwinkau (*Simple and Efficient Construction of Static Single Assignment Form*, CC 2013); Ron Cytron, Jeanne Ferrante, Barry K. Rosen, Mark N. Wegman & F. Kenneth Zadeck (*ACM TOPLAS* 1991) | Academic papers |
| `ALG-062` | Knoop–Rüthing–Steffen Lazy Code Motion (PRE) | Jens Knoop, Oliver Rüthing & Bernhard Steffen (*Lazy Code Motion*, PLDI 1992; *Optimal Code Motion: Theory and Practice*, *ACM TOPLAS* 1994) | Academic papers |
| `ALG-063` | Andersen Inclusion-Based Pointer Analysis with Online Cycle Detection | Lars Ole Andersen (*Program Analysis and Specialization for the C Programming Language*, PhD thesis, DIKU 1994); Ben Hardekopf & Calvin Lin (*The Ant and the Grasshopper: Fast and Accurate Pointer Analysis for Millions of Lines of Code*, PLDI 2007); Robert Endre Tarjan (SCC, *SIAM J. Comput.* 1972) | Academic papers / thesis |
| `ALG-064` | IFDS / IDE Interprocedural Dataflow Tabulation | Thomas Reps, Susan Horwitz & Mooly Sagiv (*Precise Interprocedural Dataflow Analysis via Graph Reachability*, POPL 1995); Mooly Sagiv, Thomas Reps & Susan Horwitz (*Precise Interprocedural Dataflow Analysis with Applications to Constant Propagation*, *TCS* 1996) | Academic papers |
| `ALG-065` | 2D Affine Polyhedral Loop Scheduling & Tiling | Paul Feautrier (*Some Efficient Solutions to the Affine Scheduling Problem*, *IJPP* 1992); Uday Bondhugula, Albert Hartono, J. Ramanujam & P. Sadayappan (*A Practical Automatic Polyhedral Parallelizer and Locality Optimizer*, PLDI 2008); Joseph Fourier & Theodore Motzkin (FM elimination) | Academic papers |
| `ALG-066` | SSA Chordal Graph Coloring, Belady-Weighted Spilling & Parallel Copy Lowering | Sebastian Hack, Daniel Grund & Gerhard Goos (*Register Allocation for Programs in SSA-Form*, CC 2006); Robert Endre Tarjan & Mihalis Yannakakis (MCS, *SIAM J. Comput.* 1984); Laszlo A. Belady (MIN replacement, *IBM Syst. J.* 1966); Laurence Rideau, Bernard Paul Serpette & Xavier Leroy (*Tilting at Windmills with Coq: Formal Verification of a Compilation Algorithm for Parallel Moves*, *JAR* 2008) | Academic papers |
| `ALG-067` | Swing Modulo Scheduling (SMS) | Josep Llosa, Antonio González, Eduard Ayguadé & Mateo Valero (*Swing Modulo Scheduling: A Lifetime-Sensitive Approach*, PACT 1996) | Academic paper |
| `ALG-068` | Earley Parser with Leo Right-Recursion Optimization & SPPF | Jay Earley (*An Efficient Context-Free Parsing Algorithm*, *CACM* 1970); Joop M. I. M. Leo (*A General Context-Free Parsing Algorithm Running in Linear Time on Every LR(k) Grammar Without Using Lookahead*, *TCS* 1991); Elizabeth Scott (*SPPF-Style Parsing From Earley Recognisers*, *ENTCS* 2008) | Academic papers |
| `ALG-069` | Comptime Canonical LR(1) / Core-Merged Table Generator & CMTT Staged Parser | Donald E. Knuth (*On the Translation of Languages from Left to Right*, *Inf. Control* 1965); Joel E. Denny & Brian A. Malloy (*The IELR(1) Algorithm for Generating Minimal LR(1) Parser Tables*, *SCP* 2010); Aleksandar Nanevski, Frank Pfenning & Brigitte Pientka (CMTT, *ACM TOCL* 2008) | Academic papers |
| `ALG-070` | CEGIS Bit-Vector Superoptimizer | Henry Massalin (*Superoptimizer: A Look at the Smallest Program*, ASPLOS 1987); Armando Solar-Lezama (*Program Synthesis by Sketching*, PhD thesis, UC Berkeley 2008); Sumit Gulwani et al. (*Synthesis of Loop-Free Programs*, PLDI 2011) | Academic papers / thesis |

### Cryptography & Channel Coding (`gc_alg_crypto_coding`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-071` | Bitsliced Constant-Time AES-256-GCM | Joan Daemen & Vincent Rijmen (AES, NIST [FIPS 197](https://csrc.nist.gov/pubs/fips/197/final)); Morris Dworkin (GCM, NIST [SP 800-38D](https://csrc.nist.gov/pubs/sp/800/38/d/final)); Joan Boyar & René Peralta (*A New Combinational Logic Minimization Technique*, SEA 2010; *A Small Depth-16 Circuit for the AES S-Box*, SEC 2012); Thomas Pornin ([BearSSL](https://bearssl.org/constanttime.html) constant-time design) | NIST standards / `MIT` (BearSSL reference) |
| `ALG-072` | X25519 Constant-Time Montgomery Ladder | Daniel J. Bernstein (*Curve25519: New Diffie-Hellman Speed Records*, PKC 2006); Peter L. Montgomery (1987); A. Langley, M. Hamburg & S. Turner ([RFC 7748](https://www.rfc-editor.org/rfc/rfc7748), 2016) | IETF RFC 7748 |
| `ALG-073` | Ed25519 Signatures & Pippenger Multi-Scalar Batch Verification | Daniel J. Bernstein, Niels Duif, Tanja Lange, Peter Schwabe & Bo-Yin Yang (*High-Speed High-Security Signatures*, CHES 2011 / *JCEN* 2012); S. Josefsson & I. Liusvaara ([RFC 8032](https://www.rfc-editor.org/rfc/rfc8032), 2017); Nicholas Pippenger (*On the Evaluation of Powers and Monomials*, *SIAM J. Comput.* 1980) | IETF RFC 8032 / Academic papers |
| `ALG-074` | ML-KEM-768 (Kyber) & SHA-3 / SHAKE | Joppe Bos, Léo Ducas, Eike Kiltz, Tancrède Lepoint, Vadim Lyubashevsky, John M. Schanck, Peter Schwabe, Gregor Seiler & Damien Stehlé (CRYSTALS-Kyber); NIST [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final) (ML-KEM, 2024); Guido Bertoni, Joan Daemen, Michaël Peeters & Gilles Van Assche (Keccak / NIST [FIPS 202](https://csrc.nist.gov/pubs/fips/202/final), 2015) | NIST FIPS 203 & FIPS 202 |
| `ALG-075` | SIMD Nibble-LUT Cauchy Reed–Solomon GF(2⁸) Erasure Coding | Irving S. Reed & Gustave Solomon (1960); Johannes Blömer et al. (*An XOR-Based Erasure-Resilient Coding Scheme*, ICSI TR-95-048, 1995); James S. Plank, Kevin M. Greenan & Ethan L. Miller (*Screaming Fast Galois Field Arithmetic Using Intel SIMD Instructions*, FAST 2013) | Academic papers |
| `ALG-076` | Parity-Precoded LT Fountain Code with Inactivation Decoding | Michael Luby (*LT Codes*, FOCS 2002); Amin Shokrollahi (*Raptor Codes*, *IEEE Trans. Inf. Theory* 2006; inactivation decoding) | Academic papers |
| `ALG-077` | Binary BCH Error-Correcting Codes | Alexis Hocquenghem (1959); R. C. Bose & D. K. Ray-Chaudhuri (*Inf. Control* 1960); Elwyn R. Berlekamp (1968) & James L. Massey (1969); Robert T. Chien (*IEEE Trans. Inf. Theory* 1964); G. David Forney Jr. (*IEEE Trans. Inf. Theory* 1965) | Academic papers |
| `ALG-078` | Shamir (t, n) Secret Sharing & Berlekamp–Welch Error-Correcting Reconstruction | Adi Shamir (*How to Share a Secret*, *CACM* 1979); Lloyd R. Welch & Elwyn R. Berlekamp (U.S. Patent 4,633,470, 1986; Peter Gemmell & Madhu Sudan, *IPL* 1992) | Academic papers |
| `ALG-079` | Argon2id Memory-Hard KDF & BLAKE2b | Alex Biryukov, Daniel Dinu & Dmitry Khovratovich (*Argon2: New Generation of Memory-Hard Functions for Password Hashing*, EuroS&P 2016; [RFC 9106](https://www.rfc-editor.org/rfc/rfc9106.html), 2021); Jean-Philippe Aumasson et al. (BLAKE2b, [RFC 7693](https://www.rfc-editor.org/rfc/rfc7693.html), 2015) | IETF RFC 9106 & RFC 7693 |
| `ALG-080` | Binary FRI Low-Degree Proximity Test | Eli Ben-Sasson, Iddo Bentov, Yinon Horesh & Michael Riabzev (*Fast Reed–Solomon Interactive Oracle Proofs of Proximity*, ICALP 2018); Amos Fiat & Adi Shamir (CRYPTO 1986) | Academic papers |

### Compression & Machine Learning (`gc_alg_compression_ml`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-081` | 4-Way Interleaved rANS & tANS Entropy Coders | Jarosław Duda (*Asymmetric Numeral Systems: Entropy Coding Combining Speed of Huffman Coding with Compression Rate of Arithmetic Coding*, 2009/2014); Fabian Giesen (*Interleaved Entropy Coders*, 2014) | Academic papers / Public domain concepts |
| `ALG-082` | Optimal-Parsing LZ Block + 3-Stream tANS Compressor | Jacob Ziv & Abraham Lempel (1977); Jarosław Duda (tANS, 2014); block architecture inspired by Yann Collet's Zstandard / Finite State Entropy ([RFC 8878](https://www.rfc-editor.org/rfc/rfc8878)) | Academic papers / IETF RFC 8878 |
| `ALG-083` | PPM Method D & 64-bit Exact Range Arithmetic Coding | John G. Cleary & Ian H. Witten (PPM, *IEEE Trans. Commun.* 1984); Alistair Moffat (PPMC, 1990); Paul G. Howard (*The Design and Analysis of Efficient Lossless Data Compression Systems* / PPMD, PhD thesis, Brown 1993); Ian H. Witten, Radford M. Neal & John G. Cleary (arithmetic coding, *CACM* 1987) | Academic papers / thesis |
| `ALG-084` | Leiden Community Detection (Constant Potts Model) | Vincent A. Traag, Ludo Waltman & Nees Jan van Eck (*From Louvain to Leiden: Guaranteeing Well-Connected Communities*, *Scientific Reports* 2019); V. A. Traag, P. Van Dooren & Y. Nesterov (CPM, *Phys. Rev. E* 2011) | Academic papers |
| `ALG-085` | Multilevel Balanced k-Way Graph Partitioning | George Karypis & Vipin Kumar (*A Fast and High Quality Multilevel Scheme for Partitioning Irregular Graphs*, *SIAM J. Sci. Comput.* 1998; METIS); Charles M. Fiduccia & Robert M. Mattheyses (*A Linear-Time Heuristic for Improving Network Partitions*, DAC 1982) | Academic papers |
| `ALG-086` | Log-Domain HMM & Linear-Chain CRF (Viterbi, Baum–Welch, L-BFGS) | Andrew J. Viterbi (1967); Leonard E. Baum et al. (*Ann. Math. Statist.* 1970); John Lafferty, Andrew McCallum & Fernando Pereira (*Conditional Random Fields*, ICML 2001); Dong C. Liu & Jorge Nocedal (L-BFGS, *Math. Program.* 1989) | Academic papers |
| `ALG-087` | Tree-Reweighted Sequential Message Passing (TRW-S) | Vladimir Kolmogorov (*Convergent Tree-Reweighted Message Passing for Energy Minimization*, *IEEE TPAMI* 2006) | Academic paper |
| `ALG-088` | Jonker–Volgenant Linear Assignment & Log-Domain Sinkhorn Optimal Transport | Roy Jonker & Anton Volgenant (*A Shortest Augmenting Path Algorithm for Dense and Sparse Linear Assignment Problems*, *Computing* 1987); Richard Sinkhorn & Paul Knopp (1967); Marco Cuturi (*Sinkhorn Distances*, NeurIPS 2013); Gabriel Peyré & Marco Cuturi (*Computational Optimal Transport*, 2019) | Academic papers |
| `ALG-089` | HNSW Approximate Nearest Neighbor Search with Deletion Repair | Yury A. Malkov & Dmitry A. Yashunin (*Efficient and Robust Approximate Nearest Neighbor Search Using Hierarchical Navigable Small World Graphs*, *IEEE TPAMI* 2020) | Academic paper |
| `ALG-090` | 2D Complex Fast Multipole Method & 3D Barnes–Hut | Leslie Greengard & Vladimir Rokhlin (*A Fast Algorithm for Particle Simulations*, *J. Comput. Phys.* 1987); Josh Barnes & Piet Hut (*A Hierarchical O(N log N) Force-Calculation Algorithm*, *Nature* 1986); Guy M. Morton (Z-order curve, 1966) | Academic papers |

### Distributed Systems, Databases & Virtual Machines (`gc_alg_distributed_vm`)

| ID | Algorithm / Data Structure | Original Author(s) & Reference | Reference License / Standard |
|---|---|---|---|
| `ALG-091` | Fault-Injected Raft Consensus Cluster (Joint Consensus & Pre-Vote) | Diego Ongaro & John Ousterhout (*In Search of an Understandable Consensus Algorithm*, USENIX ATC 2014; Ongaro PhD thesis, Stanford 2014) | Academic paper / thesis |
| `ALG-092` | MVCC & Cahill Serializable Snapshot Isolation (SSI) | Michael J. Cahill, Uwe Röhm & Alan D. Fekete (*Serializable Isolation for Snapshot Databases*, SIGMOD 2008 / *ACM TODS* 2009); Hal Berenson et al. (SIGMOD 1995) | Academic papers |
| `ALG-093` | ARIES Write-Ahead Logging & Crash Recovery (CLRs) | C. Mohan, Don Haderle, Bruce Lindsay, Hamid Pirahesh & Peter Schwarz (*ARIES: A Transaction Recovery Method Supporting Fine-Granularity Locking and Partial Rollbacks Using Write-Ahead Logging*, *ACM TODS* 1992) | Academic paper |
| `ALG-094` | Fugue Text CRDT & Commutative Replicated Tree Move | Matthew Weidner & Martin Kleppmann (*The Art of the Fugue: Minimizing Interleaving in Collaborative Text Editing*, arXiv 2023 / *IEEE TPDS* 2025); Martin Kleppmann, Dominic P. Mulligan, Victor B. F. Gomes & Alastair R. Beresford (*A Highly-Available Move Operation for Replicated Trees*, *IEEE TPDS* 2021/2022) | Academic papers |
| `ALG-095` | Incremental Topological Ordering & Shortest Deadlock Cycle Detection | David J. Pearce & Paul H. J. Kelly (*A Dynamic Topological Sort Algorithm for Directed Acyclic Graphs*, *ACM JEA* 2006) | Academic paper |
| `ALG-096` | Work-Stealing Parallel Merge Sort, Blelloch Scan & Strassen Multiplication | Robert D. Blumofe et al. (Cilk, PPoPP 1995); Guy E. Blelloch (*Prefix Sums and Their Applications*, 1990); Volker Strassen (*Gaussian Elimination is Not Optimal*, *Numer. Math.* 1969) | Academic papers |
| `ALG-097` | Chandy–Lamport Global Snapshot & Dijkstra–Scholten Termination Detection | K. Mani Chandy & Leslie Lamport (*Distributed Snapshots: Determining Global States of Distributed Systems*, *ACM TOCS* 1985); Edsger W. Dijkstra & Carel S. Scholten (*Termination Detection for Diffusing Computations*, *IPL* 1980) | Academic papers |
| `ALG-098` | Wing–Gong / Lowe Concurrent History Linearizability Checker | Maurice P. Herlihy & Jeannette M. Wing (*Linearizability: A Correctness Condition for Concurrent Objects*, *ACM TOPLAS* 1990); Jeannette M. Wing & Chun Gong (*Testing and Verifying Concurrent Objects*, *JPDC* 1993); Gavin Lowe (*Testing for Linearizability*, *Concurrency Comput.: Pract. Exper.* 2017) | Academic papers |
| `ALG-099` | Columnar Push/Pull Zero-Materialization Query Execution Engine | Goetz Graefe (Volcano iterator model, *IEEE TKDE* 1994); Thomas Neumann (*Efficiently Compiling Efficient Query Plans for Modern Hardware*, *PVLDB* 2011); Peter Boncz, Marcin Zukowski & Niels Nes (MonetDB/X100 vectorized execution, CIDR 2005) | Academic papers |
| `ALG-100` | NaN-Rotated Tagged Bytecode VM & Incremental Yuasa Tri-Color GC | IEEE 754-2019 (NaN tagging / pointer-rotation technique popularized in JavaScriptCore / LuaJIT); Edsger W. Dijkstra et al. (tri-color marking, *CACM* 1978); Taichi Yuasa (*Real-Time Garbage Collection on General-Purpose Machines*, *J. Syst. Softw.* 1990) | IEEE standard / Academic papers |

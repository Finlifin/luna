# hardware_kit

The [public Flurry API](src/lib.fl) exposes a directory of LLVM and GCC
targets and a borrowed reader for their complete local catalogs. The
[typed model](#using-the-model) also provides checked estimates for 39
x86-64 and 28 AArch64 forms, eight tuning identities and seven schedules.
The package depends only on `std`. Normal builds, the directory and the
typed model require no external files, host probing or generators.

## Processor defaults without a snapshot

[Per-backend modules](src/arch) hold the 1,175 LLVM processor entries,
16 aliases and 1,875 named switches as ordinary Flurry data. The public
[processor type](src/model/processor.fl) keeps the canonical CPU name,
schedule identity and independent feature and tuning masks. It uses the
exact upstream target spelling, including `X86`, `AArch64`, `AMDGPU`
and the separate `R600` entry.

```flurry
use hardware_kit.LlvmProcessor;
use std.prelude.*;

pub fn default_avx512f(cpu: str) -> ?bool {
    let entry? = LlvmProcessor.lookup("X86", cpu) else { return null; }
    entry.has_feature("avx512f")
}
```

For example, `znver4` returns true, `skylake` returns false, and an
unknown processor or flag returns null. `has_tuning("branchfusion")`
queries the separate tune closure. Use `name()` for the canonical key
when calling `Catalog.schedule_class`. These are LLVM MC defaults before
triple-specific processing and user overrides. They cannot establish
host capabilities, OS state or legality of a particular encoding.

## Full catalogs

The [inventory](src/catalog/inventory) pins 130 local shards with their
upstream revisions, sizes, counts and SHA-256 digests. Feed a shard to
`Catalog.parse` to access its contents. The package performs no implicit
file I/O. The [catalog example](examples/catalog/src/main.fl) reads each
shard, checks every primary LLVM instruction and R600 instruction against
the corresponding MC opcode table, queries Zen 4 and looks up a GCC
reservation.

| Family | Shards | Records | Contents at the pinned revisions |
| --- | ---: | ---: | --- |
| `llvm` | 25 | 1,666,360 | All 30 CMake TableGen roots, including experimental backends, with every JSON v1 definition, field, class membership list and format version |
| `schedule` | 25 | 451,884 | 26 MC table sets with 135,956 opcodes, 1,175 processor rows, 1,875 named feature switches, 154 models, 239,771 schedule classes, resources, timings and itineraries |
| `descriptions` | 26 | 202,219 | LLVM target source indexes and original lines, including template definitions, the three unused Hexagon fragments and shared TargetParser inputs |
| `gcc` | 54 | 136,845 | 53 config directory names and a common shard, covering 2,189 files, 473 MD files and two MD templates, 7,412 instruction reservations, options and native tables |

Record counts include shared definitions repeated by different TableGen
roots. A directory name can group multiple machines or ABIs. Counts do
not represent distinct physical instructions or implemented luna backends.

### Rebuild or verify

Run from the repository root with Python 3.10+, Git and `llvm-tblgen-21`
21.1.8. Use clean [LLVM](https://github.com/llvm/llvm-project/tree/2078da43e25a4623cab2d0d60decddf709aaea28)
and [GCC](https://github.com/gcc-mirror/gcc/tree/5b20e84da8481892231706e9a002f3a1fd06e9d4)
checkouts under `~/gitsrc/llvm-project` and `~/gitsrc/gcc`, or pass their
parent with `--sources`. The adapters perform no downloads. The processor projection uses the repository luna formatter. Allow several
GiB of temporary disk and at least 20 GiB of available memory for AMDGPU.

```sh
python3 -B packages/hardware_kit/tools/import_all.py
python3 -B packages/hardware_kit/tools/inventory.py
python3 -B -m unittest discover -s packages/hardware_kit/tools
luna run packages/hardware_kit/examples/catalog
```

For one shard use `import_all.py --family schedule --target X86`.
The offline tools keep 630,328,788 bytes of derived data under
`snapshots/<family>/<target>.fhdb` outside Git. These files include
upstream source material. Keep LLVM and GCC separate and consult
[LICENSE-LLVM](LICENSE-LLVM) and the [GCC source notices](https://github.com/gcc-mirror/gcc/blob/5b20e84da8481892231706e9a002f3a1fd06e9d4/COPYING3).
A fresh checkout needs the import step to query the full catalogs.
When updating pins, regenerate all shards and review the changes from
`inventory.py --write`. Without that option it verifies the full value
graph, index ordering, source identity and digests against the checked-in
Flurry directory, then reproduces and compares the processor modules. `Catalog.parse` checks the header and bounds on access.
It assumes immutable, previously verified input for ordering and identity.

### Finding entries

- `Family.schedule.find("X86")` returns size, count and digest.
  Enumerate every family with `len()` and `at(i)`.
- The [index](src/catalog/index.fl) sorts records by kind then key.
  Use `lookup(kind, key)` for exact matches or `lower_bound` and
  `kind_at`, `key_at`, `value_at` for ranges. Preserve the original byte
  buffer while borrowing a catalog or [value](src/catalog/value.fl).
  A missing key returns `null`. A stored null has kind `.absent`.
  `decimal()` preserves arbitrary signed integers. `number()` checks
  conversion to `usize`.
- In `llvm/X86`, look up `("class", "Instruction")` for the list of names
  and `("def", "VADDPSZrr")` for the 512-bit packed float add definition,
  including predicates. Secondary TableGen roots prefix the kind with
  their file stem, e.g. `R600.def` and `RISCVGISel.class`.
- In `schedule/X86`, `mc.cpu` holds the model, explicit feature and tune
  bits and their separate implication closures. `mc.flag` maps names like
  `avx512f` to a bit and its implications. The [MC adapter](src/providers/llvm/machine.fl)
  joins CPU, opcode and class with `schedule_class("znver4", "VADDPSZrr")`.
  `schedule_entry("znver4", "VADDPSZrr", .write_latency, 0usize)` returns
  the first latency entry. Class status can be `static`, `invalid` or
  `variant`. Only static ranges yield entries. Resolve variants with
  operand and target context before using them. R600 uses `.table = .r600`
  in AMDGPU. Availability of an estimate never authorizes an instruction.
- GCC records use the directive as kind and a name plus source location
  as key. Seek `("define_insn_reservation", "znver1_call@")` in `gcc/i386`
  and check the kind and full `name` field. Keys normalize spaces and
  truncate the label to 128 characters. Unnamed and repeated patterns
  keep unique file, line and column locations. The AST keeps includes,
  strings, conditions, iterators and unexpanded forms. Both source
  families retain file contents as `source.lines`. Native tables and
  TableGen source declarations use lexical indexes. They do not evaluate
  preprocessor branches, GCC generators or executable target hooks.

### Layout

`src/model` owns the typed ISA, CPU and target contracts. Architecture
tables live in `src/arch/<architecture>`, compiler-specific queries in
`src/providers/<compiler>`, and the binary format and inventory in
`src/catalog`. `tools/upstream` holds only the offline translation code.
The [writer](tools/snapshot.py) interns identical values within one shard.
All offsets are absolute little-endian u32 values. Children precede
parents. A 32-byte header locates the sorted index of 12-byte triples
pointing to kind, key and value. Object fields are also sorted.

## Using the model

The [comparison example](examples/compare/src/main.fl) keeps x86-64-v3
fixed and changes only tuning. Run from the repository root.

```sh
luna test packages -p hardware_kit
luna run packages/hardware_kit/examples/compare
```

```flurry
use hardware_kit.{Cost, HardwareErr, Target}

pub fn extract_cost(tune: str) -> !HardwareErr ?Cost {
    let target = Target.parse("x86-64-v3", .tune = tune)!;
    target.lookup(.x86(.pext_rrr64))
}
```

- `Target.resolve(isa, cpu)` checks architecture compatibility.
  `Target.parse` defaults to the generic schedule for that architecture.
  An unknown explicit name is an error. The package does not resolve `native`.
- `Target.lookup(form)` checks the architecture and the form's required
  feature before accessing the LLVM estimate. A v3 target tuned for Zen 4
  rejects ZMM VADDPS with `HardwareErr.MissingFeature`. A v4 target tuned
  for Skylake Client admits the ISA but returns a successful `null` estimate.
  Keep the legal baseline when a comparison needs an unavailable cost.
- `Target.evidence(form)` exposes the CPU, form, LLVM estimate and optional
  GCC scheduling cost. Use `cpu.schedule()`, `LLVM_VERSION` and `GCC_VERSION`
  to identify the models. `Cpu.gcc_cache_params()` returns compiler tuning
  defaults. `Cpu.gcc_sched_cycles` is a direct model query without ISA checks.
- The modeled x86 levels are `x86-64`, `x86-64-v2`, `x86-64-v3` and
  `x86-64-v4`. `aarch64` covers integer forms and `aarch64+simd` adds FP
  and Advanced SIMD. These profiles describe the package's feature subset.
  The backend remains responsible for actual encoding, OS availability and
  operand constraints.

For Skylake Client DIVSD the LLVM latency is 14 cycles and the GCC sched2
cost is 28. These are separate estimates under different models. They
remain independently queryable. The library never averages them or
silently substitutes one for a missing value.

## Maintaining the tables

The [x86](src/arch/x86/forms.fl) and [AArch64](src/arch/aarch64/forms.fl) modules own their typed
form enums and rows. Each row records the probe in an adjacent comment.
Keep register and memory operands, widths, immediate classes and addressing
modes separate. Extend the enum and add the matching row in the same
position. At comptime, reflection checks the count and each form's index,
the feature must belong to the architecture, and the reciprocal throughput
denominator must be nonzero. Each table freezes into an immutable array.
Indices are local to that build. Only typed forms cross the package boundary.

Each `cost(latency, micro_ops, cycles, instructions)` stores a reduced
fraction for reciprocal throughput. The instruction count is the denominator.
Latency can be zero. A missing estimate is `null`. Dispatch width does
not cap the total number of micro-ops in one instruction. The typed
[Proposal 0018](../../docs/proposal/0018-hardware-database.md) implementation
does not yet model execution ports, per-operand bypasses, measured costs
or dynamic topology. It does not change luna's optimization decisions.

## Sources and reproduction

### Replaying the LLVM schedule estimates

These values describe LLVM 21.1.8 models. Hardware measurements require separate evidence. The upstream
[CPU selector for X86](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.8/llvm/lib/Target/X86/X86.td#L1964)
maps both `znver4` and `znver5` to `Znver4Model`. The identities remain distinct.
`x86-64` selects Sandy Bridge and `skylake` selects Skylake Client.
[The AArch64 selector](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.8/llvm/lib/Target/AArch64/AArch64Processors.td#L1138)
uses Cortex A510 for `generic` and the respective Neoverse models for
`neoverse-n1` and `neoverse-v2`. [Apple M1 aliases Apple A14](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.8/llvm/lib/Target/AArch64/AArch64Processors.td#L1287)
and uses Cyclone.

Replay one operand form at a time, keeping the triple and CPU explicit.

```sh
echo 'imulq %rax, %rcx' | llvm-mca-21 -mtriple=x86_64 -mcpu=znver4 -iterations=1 --json
echo 'add x0, x1, x2' | llvm-mca-21 -mtriple=aarch64 -mcpu=apple-m1 -iterations=1 --json
```

Check `TargetInfo.CPUName` and the first region's `SummaryView.DispatchWidth`.
Use the sole entry in `InstructionInfoView.InstructionList` for `Latency`,
`NumMicroOpcodes` and `RThroughput` (cycles per instruction, reduced to a
fraction). Memory forms use the model's default assumptions. Costs cannot
justify instruction legality, purity or speculation. The default X86 model
can produce estimates for unsupported forms. We omit ZMM VADDPS because
[the Sandy Bridge model flags it as unsupported](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.8/llvm/lib/Target/X86/X86SchedSandyBridge.td#L241)
and the Skylake Client model rejects it. Generic tuning estimates beyond
the baseline ISA still require a separately authorized target ISA.

The estimates are adapted from the LLVM Project under
[Apache-2.0 WITH LLVM-exception](LICENSE-LLVM). See the
[llvm-mca manual](https://llvm.org/docs/CommandGuide/llvm-mca.html).
The eight tuning names are `generic-x86-64`, `skylake`, `zen4`, `zen5`,
`generic-aarch64`, `neoverse-n1`, `neoverse-v2` and `apple-m1`.
Use LLVM selectors `x86-64`, `skylake`, `znver4`, `znver5`, `generic`,
`neoverse-n1`, `neoverse-v2` and `apple-m1`, respectively.

### Replaying the GCC observations

The [GCC module](src/providers/gcc/tuning.fl) records results of small independent probes
with GCC 16.2.1 20260810 for x86_64-pc-linux-gnu. No GCC source, generated
automaton or raw compiler dump is bundled. Repeat the following with
`generic`, `skylake`, `znver4` and `znver5` as the tune. Check the ISA
projection separately with each x86 level.

```sh
gcc -Q -march=x86-64-v3 --help=target
gcc -O3 -march=x86-64 -mtune=skylake -Q --help=params
echo 'double f(double x, double y) { return x / y; }' |
    gcc -O3 -march=x86-64 -mtune=skylake -x c -S -fsched-verbose=5 \
        -fdump-rtl-sched2=/dev/stdout -o - -
```

Compare the emitted instruction with the requested form and take the
`cost` column of the corresponding instruction in the region dependency
dump. Probe `x + y`, `x * y` and `x / y` for `double`, then `x * y` and
`x * 12345ul` for `unsigned long`. Skip any mismatched lowering. The cache
parameters describe the compiler's assumed sizes in KiB, line size in bytes
and prefetch count. They are unsuitable for determining physical topology.

Source landmarks in the [GCC 16 branch](https://github.com/gcc-mirror/gcc/tree/5b20e84da8481892231706e9a002f3a1fd06e9d4/gcc/config/i386)
include `x86-tune-costs.h`, `i386-options.cc`, `znver.md` and `haswell.md`.
See also [insn_sched_cost](https://github.com/gcc-mirror/gcc/blob/5b20e84da8481892231706e9a002f3a1fd06e9d4/gcc/haifa-sched.cc#L1387).
That checkout postdates the installed compiler. The versioned probe
outputs determine the observations above. See GCC's
[x86 options](https://gcc.gnu.org/onlinedocs/gcc/x86-Options.html) and
[pipeline description](https://gcc.gnu.org/onlinedocs/gccint/Processor-pipeline-description.html).

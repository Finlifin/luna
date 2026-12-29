# hardware_kit

[hardware_kit](src/lib.fl) provides ISA checks, LLVM CPU defaults and a
borrowed catalog reader. It depends only on `std`. The typed cost model
covers 39 x86-64 and 28 AArch64 forms, eight tuning identities and seven
schedules. Querying those tables requires no files or host probing.

## Build and verify

Run from the repository root. These tests and the comparison example
use the typed tables and small in-memory fixtures.

```sh
luna test packages -p hardware_kit
luna test packages/hardware_kit/database
luna run packages/hardware_kit/examples/compare
```

## Optional catalog tooling

The generated LLVM declaration tree and binary snapshots are excluded.
The [index builder](database/package.fl) and the [reader](src/catalog/index.fl)
remain available. The [inventory](src/catalog/inventory) records reference
counts and digests for LLVM 21.1.8. It does not imply local availability.

The [catalog check](examples/catalog/src/main.fl) and
[rebuild example](examples/rebuild/src/main.fl) require the full declaration
tree under `database/data`. A clean checkout cannot run those two examples.
The [builder tests](database/src/tests.fl) exercise the declaration format
without those files.

## Querying supplied records

Given a catalog such as `llvm/X86.fhdb`, pass its byte slice to
`Catalog.parse` and keep the
buffer alive while using the catalog and its [values](src/catalog/value.fl).
The reader performs no implicit file I/O.

- `lookup("class", "Instruction")` returns the names of all instruction
  definitions. `lookup("def", "VADDPSZrr")` exposes the predicates and
  fields of the 512-bit add. Use `lower_bound`, `kind_at`, `key_at` and
  `value_at` for ranges. A missing key returns `null`. A stored null
  has kind `.absent`. Use `decimal()` for arbitrary signed integers.
- In `schedule/X86.fhdb`, the [MC adapter](src/providers/llvm/machine.fl)
  joins CPU, opcode and class with `schedule_class("znver4", "VADDPSZrr")`.
  Use `schedule_entry("znver4", "VADDPSZrr", .write_latency, 0usize)`
  for the first latency. Only static classes yield entries. Variants
  require operand and target context. The [catalog example](examples/catalog/src/main.fl)
  checks both cases.

## Processor defaults

The [X86](src/arch/x86) and [AArch64](src/arch/aarch64) modules hold
205 canonical LLVM processors and 16 aliases. Named capability and
tuning declarations share a [comptime closure algorithm](src/model/feature_set.fl).
The public [processor type](src/model/processor.fl) keeps both sets
independent.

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

## Using the model

The [comparison example](examples/compare/src/main.fl) keeps x86-64-v3
fixed and changes only tuning.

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
- `Target.evidence(form)` exposes the CPU, form and optional LLVM estimate.
- The modeled x86 levels are `x86-64`, `x86-64-v2`, `x86-64-v3` and
  `x86-64-v4`. `aarch64` covers integer forms and `aarch64+simd` adds FP
  and Advanced SIMD. These profiles describe the package's feature subset.
  The backend remains responsible for actual encoding, OS availability and
  operand constraints.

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

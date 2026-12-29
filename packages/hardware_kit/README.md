# hardware_kit

Query selected compiler estimates for **39 x86-64 and 28 AArch64 instruction
forms**. The package has eight tuning identities and seven LLVM schedules.
Its only package dependency is `std`. Building and querying it require no
host probing, data files, external generator, LLVM installation or GCC
installation. The two external tools below are for checking the imports.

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

The [x86](src/arch/x86_64/forms.fl) and [AArch64](src/arch/aarch64/forms.fl) modules own their typed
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
not cap the total number of micro-ops in one instruction. This initial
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

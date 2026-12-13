# target_kit

Runtime parsing for compiler target selection. `Triple.parse` accepts
`arch-vendor-os[-abi]` and `arch-os-abi`, with `unknown` as the omitted vendor.
It checks architecture, platform and ABI compatibility and borrows the vendor.
`format()` selects ELF, COFF, Mach-O or Wasm. `layout()` describes byte order,
pointer size and alignment in bytes. `DataLayout.align_to` requires power-of-two
alignment and reports offset overflow. Endianness is shared with `binary_kit`.

```flurry
use target_kit.{Triple, TargetErr}

fn next_pointer(offset: usize) -> !TargetErr usize {
    let target = Triple.parse("x86_64-unknown-linux-gnu")!;
    target.layout().pointer_offset(offset)
}
```

The architecture set covers x86, x86-64, AArch64, RISC-V 64, PowerPC 64
(both orders) and wasm32/64. Supported OS names include Linux, Windows,
macOS, FreeBSD, WASI and unknown (Wasm). ABI choices are GNU, musl, MSVC
or unspecified. ABI-specific aggregate classification stays with the backend.

`CpuFeatures.parse("+sse4.2,-avx,+avx")` borrows the original string.
`get("avx")` reports explicit enablement, disablement or absence, with the
last override winning. The parser preserves backend-specific names and
does not infer hardware capabilities.

Run `luna test packages/target_kit --sysroot library` from the repository root.

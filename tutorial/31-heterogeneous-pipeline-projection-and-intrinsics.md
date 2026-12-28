# 31. Heterogeneous Pipeline Projection and Intrinsics

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/31-heterogeneous-pipeline-projection-and-intrinsics.md)

Systems programs regularly cross execution domains—launching GPU compute kernels alongside host orchestration code, or emitting architecture-specific SIMD and barrier instructions inside portable libraries. Flurry handles both without adding target-specific grammar extensions (no `<<<...>>>` launch syntax and no string-based inline assembly templates). Instead, **pipeline projection** binds declarations to target compilation backends through ordinary typed attributes, and **open intrinsics** express target instructions using nominal enum tags with explicit output types.

## Pipeline Projection: Separating Interface from Target Execution

A projection attribute (such as a CUDA library's `^cuda.global`, built on `^attrs.compilation.project(protocol)`) tells the compiler two separate things:

1. **Public interface for callers**: Computed immediately from the declaration's signature and attribute so host code can type-check kernel launches without waiting for device code generation.
2. **Target execution domain**: Validated and lowered by the target pipeline across the kernel's entire concrete dependency closure.

Ordinary helpers do **not** need target-specific annotations to be called from a projected kernel—the target pipeline validates each concrete helper instance reachable from the kernel while leaving host calls to that helper untouched:

```flurry
use cuda;
use cuda.prelude.*;

pure fn clamp_unit(x: f32) -> f32 {
    if x < 0.0f32 {
        0.0f32
    } else if x > 1.0f32 {
        1.0f32
    } else {
        x
    }
}

^cuda.global
unsafe fn bias_clamp_kernel(input: *f32, bias: f32, output: *f32) {
    output.* = clamp_unit(input.* + bias);
}

unsafe fn submit_bias_clamp(input: *f32, output: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: bias_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (input, 0.25f32, output),
    }!;
}
```

Writing `fn` on a projected declaration describes the device entry's parameters and body—it does **not** make the declaration host-callable. Both mistakes below are caught at front-end type checking against the published projection interface:

```flurry
-- Compile-time error 1: a device-projected kernel is not host-callable, even in `unsafe`.
unsafe fn bad_direct_call(input: *f32, output: *f32) {
    bias_clamp_kernel(input, 0.25f32, output);
}

-- Compile-time error 2: `args` tuple does not match `Tuple<*f32, f32, *f32>`.
unsafe fn bad_launch_args(input: *f32, output: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: bias_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (input, output),
    }!;
}
```

## Target Intrinsics: `^attrs.compilation.intrinsic_enum` and `'intrinsic`

Target-specific instructions are declared as variants of an `enum` marked with `^attrs.compilation.intrinsic_enum` (for example, the standard library's [`std.asm.X86`](../library/std/asm/x86.fl) and [`std.asm.AArch64`](../library/std/asm/aarch64.fl)). Each variant carries a **nominal tag identity**—two identically named variants in different `^attrs.compilation.intrinsic_enum` declarations never collide.

Invoking an intrinsic uses postfix `'intrinsic(args...)` inside an `unsafe` context, with one strict output-type rule:

- **Attach `.as(T)` directly** when the instruction produces a value of type `T`: `Tag'intrinsic(args...).as(T)`.
- **Omit `.as(T)`** when the instruction produces no value: its static type defaults to `void`.

```flurry
^attrs.compilation.intrinsic_enum
enum Inst {
    fma,
    barrier,
    split_word,
}

unsafe fn hardware_fma(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}

unsafe fn sync_threads() {
    -- No `.as(...)`: static type is `void`, yet synchronization side effects are preserved.
    Inst.barrier'intrinsic(0u16);
}

unsafe fn split_u64(value: u64) -> Tuple<u32, u32> {
    -- Multi-result instructions use existing aggregate types.
    Inst.split_word'intrinsic(value).as(Tuple<u32, u32>)
}
```

Four rules prevent subtle misuses of `'intrinsic`:

1. **No bidirectional output inference**: Surrounding annotations (`let x: f32 = ...` or function return types) never substitute for `.as(T)`. Without an immediately attached `.as(T)`, the call has type `void`.
2. **Chained `.as(...)`**: In `Inst.fma'intrinsic(a, b, c).as(f32).as(u32)`, the *first* `.as(f32)` specifies the intrinsic's output type, while the *second* `.as(u32)` is an ordinary value conversion on the resulting `f32`.
3. **Mandatory `unsafe` boundary**: Calling `'intrinsic(...)` outside an `unsafe fn` or `unsafe { ... }` block is rejected statically, even when the tag and types are valid.
4. **Optimizer opacity**: `void` never means "dead code." Before target validation attaches an explicit behavioral contract, generic optimization passes cannot delete, duplicate, hoist, or reorder any intrinsic.

```flurry
-- Compile-time error 1: missing `.as(f32)` makes the intrinsic call `void`, not `f32`.
unsafe fn missing_output_type(a: f32, b: f32, c: f32) -> f32 {
    let result: f32 = Inst.fma'intrinsic(a, b, c);
    result
}

-- Compile-time error 2: calling an intrinsic outside `unsafe`.
fn missing_unsafe(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}
```

## Target Features, Compile-Time Pruning, and Runtime ISA Gates

Flurry separates three different target-feature questions so static compilation flags and runtime CPU detection never get conflated:

| Query / Attribute | Scope & Evaluation Time | Purpose |
|---|---|---|
| `build.target` (`arch`, `os`, `pointer_bits`, `features`) | Compile time (host pipeline target) | Static host-target selection and `inline if` pruning; never mutated by device projection attributes |
| `build.package_metadata("cuda").features` | Compile time (explicit dependency metadata) | Reading device-specific configuration (returns `?T`; `null` handled explicitly by the library) |
| `^attrs.compilation.target_feature("avx2")` | Compile-time codegen + `unsafe` call gate | Emitting ISA-specific host functions dispatched dynamically after runtime CPU detection |

Compile-time `inline if` removes the untaken branch **before** target validation constructs the dependency closure. By contrast, a runtime `if` retains **both** branches in the closure, so guarding an unsupported instruction behind a runtime `bool` is rejected on targets that lack that instruction:

```flurry
pub fn portable_fma(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        unsafe {
            Inst.fma'intrinsic(a, b, c).as(f32)
        }
    } else {
        a * b + c
    }
}

-- Compile-time error on targets without FMA: both runtime `if` arms enter target validation.
unsafe fn bad_runtime_guard(use_hw: bool, a: f32, b: f32, c: f32) -> f32 {
    if use_hw {
        Inst.fma'intrinsic(a, b, c).as(f32)
    } else {
        a * b + c
    }
}
```

When a host binary must run on baseline CPUs yet dispatch to AVX2 on capable machines at runtime, mark the specialized function with `^attrs.compilation.target_feature("avx2")`. The function itself may remain safe, while any caller whose static feature set does not include `avx2` must enter an `unsafe { ... }` block after checking hardware support at runtime (and cannot coerce the function into an ordinary safe function pointer):

```flurry
^attrs.compilation.target_feature("avx2")
fn dot_avx2(a: Slice<f32>, b: Slice<f32>) -> f32 {
    -- AVX2-enabled implementation.
    0.0f32
}

fn dot_scalar(a: Slice<f32>, b: Slice<f32>) -> f32 {
    0.0f32
}

fn dot_dispatch(has_avx2: bool, a: Slice<f32>, b: Slice<f32>) -> f32 {
    if has_avx2 {
        unsafe { dot_avx2(a, b) }
    } else {
        dot_scalar(a, b)
    }
}
```

## Host/Device Contract Boundaries and Wrapper Design

Keep three practical rules in mind when building wrappers around projected kernels or target intrinsics:

- **`inline fn` vs. `quote fn` wrappers**: `inline fn` conveys inlining intent while keeping ordinary function identity; `quote fn` guarantees deterministic call-site expansion while evaluating each ordinary argument once. **Neither** bypasses target validation—every expanded intrinsic and reachable helper is still checked by the active target backend.
- **Host vs. device metadata isolation**: Inside a `^cuda.global` kernel, `build.target` still describes the host pipeline. Always read device capabilities explicitly from `build.package_metadata("<pkg>").features`.
- **Host-to-device lifetime contracts**: Submitting a kernel via a launch API obeys ordinary affine move and `Drop` rules at the call site, while buffer liveness until asynchronous device completion and error-path cleanup belong explicitly to the launch library's synchronization contract.

## Key Takeaways

- Pipeline projection (`^cuda.global` / `^attrs.compilation.project`) separates front-end interface checking from target code generation, allowing ordinary helpers to enter a kernel's concrete dependency closure without re-annotation while blocking direct host calls to device entries.
- Declare target instruction tags with `^attrs.compilation.intrinsic_enum` and invoke them inside `unsafe` via `Tag'intrinsic(args...).as(T)` (defaulting to `void` when `.as(T)` is omitted, with no surrounding type inference).
- Use `inline if` with `build.target.features.get(.feat) matches true?` for compile-time target pruning, `build.package_metadata(...)` for device configuration, and `^attrs.compilation.target_feature(...)` + an `unsafe` call gate for runtime CPU dispatch.

---

**Navigation:** [← 30. Progressive Contracts and Verified Code](30-progressive-contracts-and-verified-code.md) · [Tutorial Index](README.md) · [32. Architecture Patterns and Built-in / std Quick-Reference Index →](32-architecture-patterns-and-stdlib-index.md)

**Further Reading:** [Pipeline Projection Overview](../docs/pipeline-projection/index.md) · [Projected Declarations and Type Interfaces](../docs/pipeline-projection/declarations-and-interfaces.md) · [Intrinsics and Output Types](../docs/pipeline-projection/intrinsics.md) · [Target Validation and Assembly Wrappers](../docs/pipeline-projection/target-validation-and-assembly.md) · [`std.asm.X86`](../library/std/asm/x86.fl)

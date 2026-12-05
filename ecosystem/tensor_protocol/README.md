# `lang.flurry.tensor_protocol` (Tier 2 Official Thin Protocol Package)

## Package Boundary

`tensor_protocol` defines the official Tier 2 thin protocol contracts for heterogeneous tensor storage, backend kernel dispatch, automatic differentiation, static shape broadcasting, and GPU pipeline projection. It depends on Tier 1 (`builtin`, `meta`, `std`) and Tier 2 `lang.flurry.numerics`.

- **Storage & Views**: `TensorStorage<device: Symbol>`, `TensorView`, `HostTensorAlloc` (allocator-passing host transfer using Flurry's runtime-dependent allocator clause and `builtin.Slice` — no `MutSlice`).
- **Operator & Differentiation Protocols**: `TensorOp<backend: Symbol>`, `AlgebraicTensorOp<backend: Symbol, Scalar :- numerics.Ring>`, `Differentiable<mode: Symbol>`, `ScalarDifferentiable<mode: Symbol, Scalar :- numerics.Field>`.
- **GPU Pipeline Projection**: `GpuProjection<target: Symbol>` (accepting `comptime ir: meta.compilation.IIR.Func`), `DeviceStream<target: Symbol>`, `GridDim`, `BlockDim`, `LaunchBounds`.
- **Descriptors & Static Shape Rules**: `DTypeTag`, `MemoryOrder`, `DeviceId`, `TensorLayout<.A, .allocator>`, pure comptime `is_broadcastable`, `broadcast_shape`, `shape_element_count`.
- **Domain Metadata Attributes (`attrs`)**: `target_device`, `memory_order`, `differentiable`, `fuse_group` (using domain-prefixed keys, never `__flurry_*`).
- **Domain Error**: `TensorErr` (bridging `numerics.NumericErr`).

## Explicitly Excluded (Tier 1 / Tier 3 Boundary)

- **Tier 1 (`attrs.compilation.pipeline`, `meta.compilation.IIR`, `meta.runtime.invoke`)**: compiler pipeline projection hooks and static-shape comptime rules live in Tier 1.
- **Tier 2 (`numerics`)**: abstract algebraic traits (`Ring`, `Field`, `VectorSpace`) live in `lang.flurry.numerics`.
- **Tier 3 (community/vendor backends)**: CUDA/cuBLAS/PTX compilers (`cuda`, `cuda_compile`), ROCm, Metal, Vulkan-Compute, WebGPU, CPU BLAS (`cpu_blas`), autograd tape engines, and dynamic multi-dimensional `Tensor` runtime structs live strictly in Tier 3 packages.

## Exported APIs

| Module | Public Exports |
|---|---|
| `errors` | `TensorErr` |
| `types` | `DTypeTag`, `MemoryOrder`, `DeviceId`, `TensorLayout`, `is_broadcastable`, `broadcast_shape`, `shape_element_count` |
| `storage` | `TensorStorage`, `TensorView`, `HostTensorAlloc` |
| `ops` | `TensorOp`, `AlgebraicTensorOp`, `Differentiable`, `ScalarDifferentiable` |
| `gpu` | `GridDim`, `BlockDim`, `LaunchBounds`, `GpuProjection`, `DeviceStream` |
| `attrs` | `target_device`, `memory_order`, `differentiable`, `fuse_group` |

## Tier 3 Usage & Pipeline Projection Sketch

```flurry
-- In a Tier 3 package `cuda_backend`:
use builtin.{Slice, usize, void}
use meta.compilation;
use std.mem.Layout;
use tensor_protocol.{BlockDim, GpuProjection, GridDim, LaunchBounds, TensorErr, TensorStorage};

pub struct CudaKernelHandle {
    cubin_slot: usize,
}

pub struct CudaDevice {
    ordinal: u32,
}

impl GpuProjection<.cuda> for CudaDevice {
    assoc KernelHandle: Type = CudaKernelHandle;
    assoc LaunchConfig: Type = LaunchBounds;

    fn compile_entry(comptime ir: compilation.IIR.Func) -> !TensorErr CudaKernelHandle {
        -- Invokes Tier 3 `cuda_compile` via `meta.runtime.invoke(..., meta.compilation.IIR.access(ir))`
        CudaKernelHandle { cubin_slot: 0usize }
    }

    unsafe fn dispatch(*self, kernel: *CudaKernelHandle, config: LaunchBounds) -> !TensorErr void {
        -- Submits kernel via CUDA Driver API using config.grid / config.block
        ()
    }

    fn synchronize(*self) -> !TensorErr void {
        ()
    }
}
```

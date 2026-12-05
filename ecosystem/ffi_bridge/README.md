# `ffi_bridge` (`lang.flurry.ffi_bridge`)

Official **Tier 2 thin protocol package** for cross-language FFI marshaling, ABI-stable buffer/string descriptors, foreign resource release, and compile-time layout checks.

## Package Boundary

Tier 1 provides low-level calling convention attributes (`^attrs.abi(...)`), ABI stability anchoring (`^attrs.stable_since(...)`), and minimal `std.ffi` C scalar primitives. Flurry has **no `extern` keyword**. `ffi_bridge` builds typed, allocator-explicit marshaling protocols above Tier 1 without embedding any foreign runtime or OS library loader.

### Explicitly Excluded (Tier 3 Responsibility)

- Concrete C, POSIX, Win32, JNI, Python C-API, Ruby, or WebAssembly host bridge implementations
- Dynamic library loaders (`dlopen`, `dlsym`, `LoadLibrary`, `GetProcAddress`)
- Header parsers, bindgen code generators, or `libffi` runtime thunk emitters
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `FfiMarshalErr`
- **Value Descriptors**: `CallingConvention`, `RawForeignAddr`, `FfiSliceRepr<T>`, `FfiStrRepr`, `ForeignLayoutSpec`
- **Traits**: `FfiMarshal<abi: Symbol>`, `FfiBorrowedMarshal<abi: Symbol>`, `ForeignDrop<abi: Symbol>`, `FfiLayoutCheck<abi: Symbol>`
- **Domain Attributes** (`ffi_bridge.attrs`, plain non-`__flurry_*` keys): `target_abi`, `foreign_symbol`, `opaque_handle`, `nullable`

## Tier 3 Usage Sketch

```flurry
use attrs;
use ffi_bridge.{FfiBorrowedMarshal, FfiMarshalErr, FfiStrRepr}

^attrs.abi(.c)
pub unsafe fn inspect_foreign_str(raw: FfiStrRepr) -> !FfiMarshalErr usize {
    if raw.is_null() and not raw.is_empty() {
        return error FfiMarshalErr.NullPointer;
    }
    raw.byte_len
}
```

# `plugin_abi` (`lang.flurry.plugin_abi`)

Official **Tier 2 thin protocol package** for dynamic plugin and shared-library ABI version handshakes backed by Flurry's 128-bit Merkle `Type.type_id`, `^attrs.stable_since(...)`, and `^attrs.abi(.c)`.

## Dependencies

- **Tier 1**: `builtin`, `meta`, `attrs`, `std`
- **Tier 2**: `ffi_bridge` (`FfiMarshalErr`, `FfiStrRepr`, `RawForeignAddr`)

## Package Boundary

`plugin_abi` defines the binary handshake structures, `StableAbi` verification contract, and lifecycle interfaces so independently compiled Flurry hosts and plugins fail fast with `AbiVersionMismatch` / `TypeIdMismatch` whenever layout or field dependencies drift — without any `extern` keyword or embedded dynamic loader.

### Explicitly Excluded (Tier 3 Responsibility)

- Dynamic shared-library loading (`dlopen`, `dlsym`, `LoadLibrary`, `GetProcAddress`)
- Process-isolated, IPC, or WebAssembly plugin sandbox runtimes
- Hot-reload filesystem watchers, plugin discovery registries, or dependency resolvers
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `PluginAbiErr`
- **Constants & Helpers**: `PLUGIN_HEADER_MAGIC`, `split_type_id`
- **ABI-Stable Descriptors**: `AbiDescriptor`, `PluginHeader`, `PluginInfoHeader`, `PluginState`
- **Traits**: `StableAbi`, `PluginInterface<interface: Symbol>`, `PluginLifecycle`
- **Handshake Validators**: `check_plugin_header` (`^attrs.abi(.c)`), `verify_plugin_header`
- **Domain Attributes** (`plugin_abi.attrs`, plain non-`__flurry_*` keys): `interface_tag`, `entry_symbol`, `min_host_version`

## Tier 3 Usage Sketch

```flurry
use attrs;
use plugin_abi.{AbiDescriptor, PluginHeader, StableAbi}

^attrs.stable_since("1.0.0")
pub struct AudioPluginVtable {
    api_version: u32,
}

impl StableAbi for AudioPluginVtable {
    pure comptime fn abi_descriptor() -> AbiDescriptor {
        AbiDescriptor.from_type(AudioPluginVtable, "1.0.0")
    }
}

pub const HEADER: PluginHeader = PluginHeader.for_api(AudioPluginVtable);
```

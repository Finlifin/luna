# `config` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining format-parameterized configuration loading (`ConfigLoad<format: Symbol>`), its compile-time dual (`ComptimeConfigLoad<format: Symbol>`), read-only `ConfigSource`, `ConfigErr`, injectable `config_get` / `config_require` algebraic effects, and plain domain-prefixed `config.attrs` constructors.

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `meta`, `std` (`std.io.IoErr`, `std.mem.{AllocErr, Allocator, DefaultAllocator}`).
- **Allocator & Attribute Conventions**:
  - `ConfigLoad.load_config` parameterizes over Flurry's runtime-dependent allocator clause (`where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref`) and never hardcodes `SystemAllocator`.
  - All `config.attrs.*` constructors emit plain `config_*` top-level `meta.Object` keys and never use compiler-reserved `__flurry_*` keys.
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No TOML, YAML, JSON, INI, or `.env` lexers/parsers.
  - No filesystem discovery, directory search paths, or hot-reload file watchers.
  - No implicit process environment variable reads (`std.env.var` stays in Tier 1 `std`; layered providers live in Tier 3).

## Exported API

| Item | Kind | Description |
|---|---|---|
| `ConfigErr` | `enum` | `KeyNotFound`, `ParseFailed`, `TypeMismatch`, `SourceUnavailable`, `IoFailed(IoErr)`, `AllocFailed` |
| `ConfigLoad<format: Symbol>` | `trait` | Allocator-parameterized configuration loader (`load_config(bytes: Slice<u8>)`) |
| `ComptimeConfigLoad<format: Symbol>` | `pure comptime trait` | Compile-time dual (`load_config(bytes: List<u8>)`) with value semantics |
| `ConfigSource` | `trait` | Layered key/value source (`source_name`, `get_raw`) |
| `config_get` | `effect` | `pub effect config_get(key: str) -> ?str;` |
| `config_require` | `effect` | `pub effect config_require(key: str) -> !ConfigErr str;` |
| `config_get_or` | `fn` | Thin helper over `#config_get` returning `fallback` when absent |
| `attrs.key(path: str)` | `pure comptime fn` | `{ config_key: path }` |
| `attrs.env(var_name: str)` | `pure comptime fn` | `{ config_env: var_name }` |
| `attrs.default_str(value: str)` | `pure comptime fn` | `{ config_default: value }` |
| `attrs.secret` | `const Object` | `{ config_secret: true }` |
| `attrs.optional` | `const Object` | `{ config_optional: true }` |

## Tier 3 Usage & Handler Sketch

```flurry
use builtin.{Slice, Type, str, u8}
use config.{ConfigErr, ConfigLoad, config_get, config_get_or, config_require}
use std.mem.{AllocErr, Allocator, DefaultAllocator}
use std.string.String;

pub struct ServiceConfig
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    ^config.attrs.key("service.endpoint")
    ^config.attrs.env("SERVICE_ENDPOINT")
    endpoint: String<.A = A, .allocator = allocator>,

    ^config.attrs.key("auth.api_key")
    ^config.attrs.secret
    api_key: String<.A = A, .allocator = allocator>,
}

derive ConfigLoad<.toml>.use(toml_lib.derive_config) for ServiceConfig<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;

fn resolve_listen_addr() -> #[config_get, config_require] !ConfigErr str {
    let host = config_get_or("APP_HOST", "127.0.0.1");
    let _token = config_require("APP_AUTH_TOKEN")#!;
    host
}

fn run_in_memory() -> !ConfigErr str {
    resolve_listen_addr()# {
        config_get(k) => if k == "APP_HOST" { "0.0.0.0" } else { null },
        config_require(k) => if k == "APP_AUTH_TOKEN" { "dev-secret" } else { error ConfigErr.KeyNotFound },
    }
}
```

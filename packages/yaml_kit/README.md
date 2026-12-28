# `yaml_kit` (`lang.flurry.packages.yaml_kit`)

Production-grade **YAML 1.2 Core Schema** parser, zero-copy allocator-parametric flat DOM, streaming algebraic-effect visitor, block emitter, and Tier 2 `serialization` / `config` derivation strategies written in idiomatic Flurry.

## Architecture & Module Layout

| Module | Responsibility |
|---|---|
| `src/lib.fl` | Package entry — explicit `pub use` re-exports only (no glob re-exports). |
| `src/errors.fl` | `YamlErr` (`Display`/`Debug`/`Eq`), `deliver_domain_alloc`, and zero-sized `HandleError` adaptors (`yaml_err_to_deserialize_err`, `yaml_err_to_config_err`, `alloc_err_to_*`, `utf8_err_to_yaml_err`). |
| `src/grammar.fl` | Declarative `^attrs.layout.base_type(u8)` pattern enums (`YamlByte`, `YamlEscapeByte`, `YamlEmitByte`, `YamlOctalByte`, `YamlDigitByte`), 1-byte `^attrs.packed.bit` structs (`BlockScalarHeader`, `ParserFlags`), `BitVec` hex helpers, and YAML 1.2 Core Schema scalar resolver. |
| `src/types.fl` | Zero-niche `OptionCase` `YamlNodeId` (4-byte `?YamlNodeId`), `YamlSpan`, `YamlNode`, `YamlEntry`, `YamlOptions`, `YamlEvent` (`AsCell`), and `effect on_yaml_event`. |
| `src/scanner.fl` | `YamlCursor` (`AsCell`) with zero-copy `CowStr` fast paths for plain, single-quoted, and double-quoted scalars, all YAML 1.2 escapes (`\0`..`\UXXXXXXXX` + UTF-16 surrogates), and `|`/`>` block scalars (`-`/`+`, `1`..`9`). |
| `src/dom.fl` | Flat cache-friendly `YamlDoc<.A, .allocator>` with named `spec fn buffer(*self)` views, multi-document stream roots, dot-path queries (`get_path`), cross-allocator `Eq`, `#on_yaml_event` replay, and `impl use` protocol mounts. |
| `src/parser.fl` | Recursive-descent YAML 1.2 parser (`parse_yaml`, `parse_yaml_slice`, `stream_yaml_events`) with an active-anchor stack for cycle detection, expanded-weight alias-bomb defense, and `<<:` merge key resolution. |
| `src/emitter.fl` | `ByteWriter`-generic YAML 1.2 block emitter (`to_yaml_into`, `to_yaml_string`, `Display`), stack-allocated float formatter preserving Core Schema float syntax, and `IndentedWriter<W>`. |
| `src/codec.fl` | `YamlEncode` / `YamlDecode` with blanket bridges to Tier 2 `Serialize<.yaml>` and owned YAML decoders, internal `derive fn` primitive codecs, and `YamlDoc` Tier 2 impls (`Serialize<.yaml>`, `Deserialize<.yaml>`, `ConfigLoad<.yaml>`). |
| `src/deriving.fl` | Named `derive fn` strategies (`serialize_yaml`, `deserialize_yaml`, `yaml_schema`, `config_load_yaml`) using `meta.reflection`, `serialization.attrs.{rename, skip, skip_if_null}`, and `PartialStructGuard` cleanup for partially initialized records. |
| `src/tests.fl` | Native LLVM test suite covering YAML 1.2 Core Schema, block/flow/multidoc/anchors/merge, roundtrips, `ArenaAllocator` 0-byte zero-copy verification, `FixedBufferAllocator` OOM recovery, streaming effects, `derive fn` codecs, and adversarial rejections. |

## Borrowed and owned text

`parse_yaml`, `parse_yaml_slice`, and `YamlDoc.as(Deserialize<.yaml>).deserialize`
can keep string keys and scalar values as slices of the input. Keep the input
alive while using the document. Configuration loading and typed decoding
through `YamlDecode` return values independent of the source bytes.

The blanket `YamlDecode` implementation re-emits a subtree into a temporary
buffer. It therefore requires a decoder with an `&empty_view()` result.
`deserialize_yaml` provides this decoder automatically, including the selected
field policy, depth limit, alias budget, and merge-key setting. For handwritten
`Deserialize<.yaml>` implementations, implement
`serialization.OwnedDeserialize<.yaml, T>` on `T` to opt into this bridge
and `config_load_yaml`. A direct `YamlDecode` implementation can instead read
the subtree without re-emitting it.

## Usage

```flurry
use std.prelude.*;
use yaml_kit.{
    Deserialize,
    Serialize,
    YamlDoc,
    YamlOptions,
    deserialize_yaml,
    from_yaml_str,
    parse_yaml,
    serialize_yaml,
    stream_yaml_events,
    to_yaml_string,
    on_yaml_event,
}

-- 1. Parse YAML 1.2 DOM (zero AllocErr on DefaultAllocator, zero-copy CowStr)
let doc = parse_yaml("server:\n  host: localhost\n  port: 8080\n")!;
let port = doc.get_i64("server.port"); -- 8080?

-- 2. Derived Tier 2 Serialize<.yaml> / Deserialize<.yaml>
struct AppCfg {
    ^serialization.attrs.rename("app_name")
    name: String,
    port: u16,
}

derive Serialize<.yaml>.use(serialize_yaml(.indent = 2usize)) for AppCfg;
derive Deserialize<.yaml>.use(deserialize_yaml(.deny_unknown_fields = true)) for AppCfg;

let cfg = from_yaml_str(AppCfg, "app_name: demo\nport: 8080\n")!;
let out = to_yaml_string(cfg.ref)!;
```

## Non-Goals

- YAML 1.1 legacy implicit tags (`yes`/`no`/`on`/`off` booleans, sexagesimal numbers, leading-zero octal `010`) are intentionally excluded in favor of strict YAML 1.2 Core Schema.
- Custom application-defined `!tag` resolvers and complex non-scalar mapping keys (`? [a, b] : c`) are out of scope for v0.1.

## Attribution & References

- Implements the **YAML 1.2.2 Core Schema Specification** by Oren Ben-Kiki, Clark Evans, and Ingy döt Net (<https://yaml.org/spec/1.2.2/>) in clean-room Flurry.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.

# `lang.flurry.serialization`

Official **Tier 2 thin protocol package** defining format-parameterized serialization, streaming encoding, owned and zero-copy deserialization, structural schema metadata, compile-time dual traits, and domain attribute constructors.

## Package Boundary

- **Tier**: Tier 2 (`tier2_protocol`), external to Flurry's six Tier 1 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`).
- **Implicit prelude**: None (`implicit_prelude: false`). Downstream crates import symbols explicitly (e.g., `use serialization.{Serialize, Deserialize};`).
- **Coherence & Derivation Policy**: Because `Symbol` values carry no package ownership, this package intentionally registers **zero** `^attrs.derivation.default` strategies for open format tags. Tier 3 format crates export named derivation strategies invoked explicitly via `derive Serialize<.json>.use(json_lib.without_allocation) for MyType;`.
- **Explicitly Excluded (Tier 3 Responsibilities)**:
  - Concrete wire format encoders/decoders and state machines (JSON, CBOR, TOML, YAML, XML, Protobuf, MessagePack, Bincode, etc.).
  - Format-specific lexers, escapers, number parsers, or schema compilers.
  - Implicit global heap allocation or hardcoded `SystemAllocator`.

## Exported API

- **Errors**: `SerializeErr`, `DeserializeErr`, `SchemaErr`
- **Descriptors**: `SchemaKind`, `SchemaField`, `SchemaDescriptor<.A, .allocator>`, `StreamStep`
- **Runtime Traits**:
  - `Serialize<format: Symbol>` (`serialize_into` zero-allocation `ByteWriter` entry + default allocator-parameterized `serialize`)
  - `StreamingSerialize<format: Symbol>` (`begin_stream`, `step_stream`, `finish_stream`, default `write_all_stream`)
  - `Deserialize<format: Symbol>` (allocator-parameterized `deserialize`)
  - `ZeroCopyDeserialize<format: Symbol>` (borrowing `deserialize_borrowed`, zero allocator requirement)
  - `Schema<format: Symbol>` (`pure comptime fn schema_kind`, `pure comptime fn schema_fields`)
- **Comptime Duals** (same method names, `self` value-reference semantics, zero comptime pointers):
  - `ComptimeSerialize<format: Symbol>`
  - `ComptimeDeserialize<format: Symbol>`
- **Domain Attributes (`serialization.attrs`)** (plain `serialization_*` keys, zero `__flurry_*` keys):
  - `rename(wire_name)`, `skip`, `skip_if_null`, `flatten`, `untagged`, `default_with(provider_name)`, `tag_field(tag_name)`, `content_field(content_name)`

## Tier 3 Usage & Derivation Sketch

```flurry
use serialization.{Serialize, SerializeErr}
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, DefaultAllocator, FixedBufferAllocator}
use std.string.String;

pub struct UserRecord
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    ^serialization.attrs.rename("user_id")
    id: u64,
    ^serialization.attrs.skip
    internal_token: u32,
    label: String<.A = A, .allocator = allocator>,
}

derive Serialize<.json>.use(json_lib.without_allocation) for UserRecord<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;

fn encode_in_scratch(
    item: *UserRecord<.A = FixedBufferAllocator, .allocator = data_fba>,
    scratch_fba: *FixedBufferAllocator,
) -> ![SerializeErr, AllocErr] Vec<u8, .A = FixedBufferAllocator, .allocator = scratch_fba>
where
    quote data_fba: lift *FixedBufferAllocator,
{
    item.as(Serialize<.json>).serialize<.A = FixedBufferAllocator, .allocator = scratch_fba>()
}
```

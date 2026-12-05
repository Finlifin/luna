# `lang.flurry.schema`

Official **Tier 2 thin protocol package** defining specification-parameterized external schema description (`SchemaDescribe<specification: Symbol>`), allocator-parameterized schema document descriptors (`SchemaDoc`, `SchemaProperty`, `SchemaPrimitiveKind`), lightweight compile-time summaries (`ComptimeSchemaSummary`), unified errors (`SchemaSpecErr`), and domain attribute constructors (`schema.attrs`).

## Package Boundary

- **Tier**: Tier 2 (`tier2_protocol`), external to Flurry's six Tier 1 builtin packages.
- **Orthogonality**: Serves external contract/documentation export (JSON Schema 2020-12, OpenAPI 3.1, Protobuf v3, GraphQL SDL, etc.). Strictly separate from compiler type reflection (`meta.reflection`), PTC (`Type.predicates.*`), and formal program verification (`verification`).
- **Implicit prelude**: None (`implicit_prelude: false`).
- **Explicitly Excluded (Tier 3 Responsibilities)**:
  - Concrete JSON Schema, OpenAPI, Protobuf, Avro, or GraphQL generators, serializers, or schema validators (`openapi_gen`, `json_schema_lib`).
  - HTTP documentation servers or Swagger/Redoc bundles.
  - Hardcoded global heap allocation or implicit `SystemAllocator`.

## Exported API

- **Errors**: `SchemaSpecErr`
- **Descriptors** (allocator-parameterized where heap-backed):
  - `SchemaPrimitiveKind`
  - `SchemaProperty<.A, .allocator>` (`new`, `name`, `is_required`, `type_ref`)
  - `SchemaDoc<.A, .allocator>` (`new`, `title`, `kind`, `property_count`, `push_property`)
- **Runtime Trait**:
  - `SchemaDescribe<specification: Symbol>` (allocator-parameterized `describe_schema`)
- **Comptime Summary Trait** (single-phase comptime protocol, `self` value-reference semantics, zero comptime pointers):
  - `ComptimeSchemaSummary<specification: Symbol>` (`schema_title`, `schema_kind`)
- **Domain Attributes (`schema.attrs`)** (plain `schema_*` keys, zero `__flurry_*` keys):
  - `title(text)`, `description(text)`, `format(format_name)`, `example(text)`, `deprecated`, `read_only`, `write_only`

## Tier 3 Usage & Derivation Sketch

```flurry
use schema.{SchemaDescribe, SchemaDoc, SchemaSpecErr}
use std.mem.{AllocErr, Allocator, DefaultAllocator, FixedBufferAllocator}
use std.string.String;

^schema.attrs.title("Account")
^schema.attrs.description("Public user account payload")
pub struct Account
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    ^schema.attrs.read_only
    id: u64,
    ^schema.attrs.format("email")
    email: String<.A = A, .allocator = allocator>,
}

derive SchemaDescribe<.json_schema_2020>.use(openapi_gen.by_struct_fields) for Account<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;
```

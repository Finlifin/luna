# `database` (`lang.flurry.database`)

Official Tier 2 thin protocol package for dialect-parameterized SQL parameter binding, row decoding, connections, transactions, and mapping metadata in Flurry.

## Package Boundary

`database` defines the dialect-agnostic protocol contracts shared by Tier 3 database drivers (e.g. `postgres`, `sqlite`, `mysql`) and row derivers (`derive FromRow<.postgres>.use(pg_lib.by_column_name) for User`).

- **Organization namespace**: `lang.flurry`
- **Tier**: `.tier2_protocol`
- **Tier 1 dependencies**: `builtin`, `meta`, `std`
- **Tier 2 dependencies**: none
- **No implicit prelude**: imported explicitly via `use database.{...}`

### Explicitly Excluded (Tier 3 Only)

Per Tier 2 thin-protocol rules (`WL-10` §1.3 & §3.7), this package contains **zero** database engines or drivers:

- No PostgreSQL, MySQL, MariaDB, or SQLite wire protocol implementations
- No C FFI bindings to `libpq`, `libsqlite3`, or ODBC
- No connection pools, query builders, ORM layers, or schema migration engines
- No `^attrs.derivation.default` registrations for open `Symbol` dialect tags (Tier 3 drivers export named strategies invoked via `.use(...)`)
- No `__flurry_*` keys inside `database.attrs` (uses plain domain-prefixed keys `database_column`, `database_table`, `database_primary_key`, `database_skip`)

## Exported API

- **Errors** (`src/errors.fl`): `SqlErr` (`ConnectionFailed`, `QueryFailed`, `SyntaxError`, `ConstraintViolation`, `TypeMismatch`, `NullUnexpected`, `ColumnNotFound`, `TransactionAborted`, `SerializationFailure`, `ConnectionClosed`, `AllocFailed`)
- **Types** (`src/types.fl`): `IsolationLevel`, `SqlValueRef`
- **Traits** (`src/traits.fl`): `SqlParamSink`, `RowAccessor`, `ToSql<dialect: Symbol>`, `FromSql<dialect: Symbol>`, `FromRow<dialect: Symbol>`, `Transaction`, `Connection<dialect: Symbol>`
- **Domain Attributes** (`database.attrs`, implemented in `src/attrs_impl.fl`): `column(name: str)`, `table(name: str)`, `primary_key`, `skip`

## Tier 3 Usage & Derivation Sketch

```flurry
use builtin.{Type, i64}
use database.FromRow;
use std.mem.{Allocator, DefaultAllocator}
use std.string.String;

^database.attrs.table("users")
pub struct User
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    ^database.attrs.primary_key
    id: i64,
    ^database.attrs.column("display_name")
    name: String<.A = A, .allocator = allocator>,
}

-- Tier 3 driver `pg_lib` supplies the named derivation strategy `pg_lib.by_column_name`:
derive FromRow<.postgres>.use(pg_lib.by_column_name) for User<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;
```

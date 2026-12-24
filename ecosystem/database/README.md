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

## Execution contract (0.2)

Connections and transactions both implement `Executor<dialect>`. Call
`prepare(sql)` to obtain a `RowCursor` tied to the executor. A cursor also
implements `SqlParamSink` and `RowAccessor`. Drivers own the prepared SQL.
Slots and columns are zero based. Bind all inputs before advancing. A sink
must finish consuming or copying the input before returning. A successful
`advance()` yielding true exposes one row. Text and bytes in `SqlValueRef`
borrow that row until the next advance or close. False means exhaustion.
Read `affected()` after a completed write. Use consuming `close()` when the
caller needs to observe cleanup errors. Drivers must release abandoned
resources and never return a connection with unknown state to a pool.

`Connection<dialect>.begin_tx` checks the requested `IsolationLevel`.
`Transaction<dialect>` consumes itself on commit or rollback. Drivers must
distinguish an unknown commit outcome from a definite abort.

## Migration from 0.1

Replace dynamic parameter slices with indexed `ToSql<dialect>.to_sql`
calls on the prepared cursor. The protocol package owns logical scalar
codecs because Symbol tags do not confer orphan ownership. Drivers encode
those logical values. Domain types can supply their own codecs. Owned
`FromSql` and `FromRow` decoders declare their error type (default `SqlErr`).
Keep allocator failures in the decoder's error contract. Driver-internal
allocation failure is `SqlErr.DriverOutOfMemory`. Borrowed reads use
`RowAccessor.column_value` directly.

The mapping attributes are `database.attrs.column`, `table`, `primary_key`
and `skip`. Derivation strategies belong to Tier 3 and are selected explicitly.

# sql_kit

Typed SQL on SQLite with Flurry extended arguments. Requires the SQLite
shared library. Run `luna test packages/sql_kit --sysroot library` with Stage-0.

```flurry
use sql_kit as sql;
use std.prelude.*;

struct Person {
    id: i64,
    name: String,
    email: ?String,
}

var db = sql.open(":memory:")!;
let created = db.execute { "CREATE TABLE people(id INTEGER PRIMARY KEY, name TEXT, email TEXT)" }!;
let inserted = db.execute {
    "INSERT INTO people(id, name) VALUES(:id, :name)",
    name: "Ada", id: 42i64,
}!;
let person = db.one { Person, "SELECT * FROM people WHERE id = :id", id: 42i64 }!;
```

## Queries

- Static statements take a comptime SQL string. The parameter scanner checks
  `:name` inputs at specialization, ignores comments and quoted content, and
  shares repeated slots. SQLite checks SQL grammar and database schema during
  prepare. Use `dynamic` for runtime SQL with checked named bindings.
- `one` and `optional` reject a second row. `first` permits more rows.
  `scalar` checks both dimensions. `execute` rejects result columns before
  stepping. `all` accepts allocator clauses for the outer vector. `all_into`
  appends and retains the successful prefix on failure. Owned String and
  Vec<u8> cells currently use the default allocator.
- `typealias Find = sql.Query<Person, "SELECT * FROM people WHERE id = :id">;`
  defines a reusable query. Call `Find.one { db.ref, id: 42 }`.
- Fields decode by column name, supporting `^database.attrs.column("alias")`.
  Use `derive database.FromRow<.sqlite>.use(sql.by_column_name) for Person;`
  to expose the mapping to other packages. Custom scalar targets implement
  `Decode`. The low-level `cursor` and `dynamic` return a SQLite cursor. Import
  `database.{RowAccessor, RowCursor}` for borrowed access before advancing.
- `begin()` returns a transaction session with consuming commit and rollback.
  `transaction` commits a successful callback and the guard attempts rollback
  on early exit. Pass a callback that returns an error-qualified value.
  Keep transaction control out of raw SQL. See the SQLite driver README.

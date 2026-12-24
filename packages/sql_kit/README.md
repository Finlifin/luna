# sql_kit

Typed SQL on SQLite with Flurry extended arguments. Requires the SQLite
shared library. Run `luna test packages/sql_kit --sysroot library` with Stage-0.

```flurry
use sql_kit as sql;
use std.prelude.*;

struct Person {
    pub id: i64,
    pub name: String,
    pub email: ?String,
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

## Extended table calls

```flurry
const App = sql.Schema { people: Person }

let db = conn.tables(App);
let ada = db.people.insert { name: "Ada" }!;
let row = db.people.one { id: ada.id }!;
let page = db.people.all {
    id: sql.ge(1),
    name: sql.like("A%"),
    email: sql.is_null(),
    sql.order_by { sql.desc(.name), sql.asc(.id) },
    sql.limit(20),
    sql.offset(0),
}!;
let changed = db.people.by_id(ada.id).update { name: "Ada Lovelace" }!;
let removed = db.people.filter { id: ada.id }.delete()!;
```

Use public row fields across package boundaries. The schema produces a
typed group of table handles, borrowing the session. Use
`conn.table(Person, "people")` for a single handle. For a transaction, declare
the same schema with `Schema<.E = sqlite.Tx>`. No DDL runs implicitly.

Properties are combined with AND. Supply a plain value for equality or use
`lt`, `le`, `gt`, `ge`, `ne`, `between`, `like`, `one_of`, `is_null` or
`is_not_null`. `if_present(optional_value)` elides absent equality conditions.
A write requires at least one effective condition or explicit `delete_all()`.
`by_id` targets the field named id. Relative updates use `increment` and
`decrement`. Inserts use RETURNING and decode a complete row. Wrap a write in
a transaction when a subsequent decode error should roll it back.

Field names are checked during specialization. Order keys are checked before
execution. SQLite still enforces constraints and storage classes. Table
builders own their scratch SQL and copied inputs with default storage.
Use static SQL for an allocation-free parameter plan.

Run `luna test tests/sql_kit` and `python3 -B tests/sql_kit/reject.py` for the
external consumer and compile-time rejection cases.

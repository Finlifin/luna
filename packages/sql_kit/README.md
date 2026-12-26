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

## Streaming

Use `rows` for owned results. Each successful `next()` returns an optional
value you can keep after advancing or closing the stream. To borrow SQLite
text and blobs for one step, use `views` with a struct and a visitor.

```flurry
struct PersonView { pub id: i64, pub name: str, pub email: ?str }

fn inspect(person: PersonView) -> !sql.SqlErr bool {
    person.email.is_none()
}

let people = db.views { PersonView, "SELECT id, name, email FROM people ORDER BY id" }!;
people.each(inspect)!;
```

Both streams support `each`. A repeatable callback returns true to continue,
false to stop or an error to propagate. The call consumes the stream.
View callbacks must satisfy `nonescaping_args`. Use `str`, `Slice<u8>` or their
nullable forms for borrowed fields. Other fields use ordinary `Decode`.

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
`conn.table(Person, "people")` for a single handle. Reuse the same schema with
`tx.tables(App)` inside a transaction. No DDL runs implicitly.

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

## Comptime projections

Use a row type and its SQL table name to declare a relation. Column lookup
uses the same metadata as table calls. The projection defines both the SQL
aliases and the public fields of a generated result type.

```flurry
const p = sql.relation(Person, "people", .alias = "p");
const s = sql.relation(Sale, "sales", .alias = "s");

const Ranking = sql.Select {
    sql.from(p),
    sql.join(s, s.col(.person).eq_col(p.col(.id))),
    sql.select {
        customer: p.col(.name),
        total: sql.sum(s.col(.amount)),
        sales: sql.count(),
    },
    sql.filter { s.col(.amount).ge(.minimum) },
    sql.group_by { p.col(.id), p.col(.name) },
    sql.having { sql.count().gt(.threshold) },
    sql.sort(sql.sum(s.col(.amount)), .descending = true),
    sql.take_rows(.max_rows),
}

let rows = Ranking.all { conn.ref, minimum: 5, threshold: 0, max_rows: 10 }!;
```

This example uses a Sale with integer fields person and amount. The generated
row has customer, optional total and sales fields. A left join lifts the right
side into optional types. Reuse a query as a source with
`Ranking.subquery("ranked")`. Nested queries share the outer named parameters.
Combine conditions with `any_of`, `all_of` and `negate`. Column comparisons use
`eq_col`. Comparisons against a named parameter take its Symbol.

The builder checks visible aliases and grouping keys. The row definitions
are supplied by the application. Database schema drift, SQL functions outside
this expression set and the actual stored value types remain driver concerns.

## Defining tables

```flurry
const authors = sql.table {
    "writers",
    id: sql.primary_key(i64),
    name: sql.unique(str),
    email: ?str,
    active: sql.default_value(true),
    sql.index { .active, .name },
}
const books = sql.table {
    "books",
    id: sql.primary_key(i64),
    author: sql.references(authors, .id),
    title: str,
}
const Library = sql.Schema { authors: authors, books: books }

var conn = sql.open(":memory:")!;
conn.create(authors)!;
conn.create(books)!;
let db = conn.tables(Library);
let author = db.authors.insert { name: "Ada" }!;
let book = db.books.insert { author: author.id, title: "Notes" }!;
```

The definition generates SQLite DDL and a row type with public fields.
`str` becomes an owned String on read. The current storage mappings cover
i32, i64, bool, f64, String, Vec<u8> and nullable forms. Boolean defaults,
single-column primary and unique keys, foreign keys and multi-column
indexes are supported. `create` runs the table statement then its indexes.
Use a transaction for atomic creation. The driver enables foreign keys on
open. Use `authors.source()` to reference a definition in a projection.

Use `table.by_key(value)` for an update or delete against a declared
single-column primary key, including keys with names other than id.
A plain row struct has no primary-key metadata. Use `filter` or `by_id`
with those tables.

Table handles support `first` and `rows` with the same filters and clauses
as `all`. Reusable Query and Select types also provide `first`, `rows` and
`views`. A schema now describes both connection and transaction handles.
Drop the old executor clause when migrating transaction declarations.

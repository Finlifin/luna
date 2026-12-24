# sqlite

Native SQLite 3 driver for `database` 0.2. Loads the host SQLite library
(`libsqlite3.so.0` or `sqlite3.dll`, SQLite 3.37 or later). Run `luna test packages/sqlite`.

```flurry
use database.{Executor, RowAccessor, RowCursor, SqlParamSink}

var db = sqlite.open(":memory:")!;
var rows = db.prepare("SELECT :id AS id")!;
rows.bind(0usize, .i64_val(42i64))!;
let has_row = rows.advance()!;
let id = rows.column_value(0usize)!.as_i64();
rows.close()!;
```

Prepare a single trusted SQL statement. Bind every slot once in order, starting
at zero. Text and blobs are copied at bind time. Read views before advancing
or closing. Column names must be unambiguous. SQLite integers include booleans.
Affected counts are for completed writes on an otherwise idle connection.

Foreign key enforcement is enabled when the connection opens.

Use `begin_tx(.serializable)` with no outstanding statements. Finish all
transaction cursors before consuming the transaction. Drop attempts rollback.
A connection still in a transaction refuses new ordinary statements. Do not
issue transaction-control SQL manually or interleave writes on one connection.

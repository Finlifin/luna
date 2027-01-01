# 14. Practice: Host I/O, Formatting, and HashMap Indexing

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/14-working-with-host-io-and-files.md)

Parts 1 and 2 introduced everyday syntax, native `?T` and `!E T`, affine ownership, pointers, `MemoryView` contracts, purity tiers, and `BitVec`. This capstone brings those pieces together in a realistic host utility: a log-file indexer that resolves paths with `std.path`, reads and writes files with `std.fs` and `std.io`, aggregates counts in `std.collections.HashMap`, and formats structured reports via `Display`, `Debug`, and `ByteWriter`.

## The Problem: Indexing Structured Log Files

Suppose a service writes lines of the form `LEVEL:component:message`:

```text
INFO:auth:session started
WARN:storage:retry scheduled
ERROR:auth:token expired
INFO:storage:compaction complete
ERROR:auth:invalid signature
```

We want a program that resolves paths with `std.path`, parses lines without allocating on blank or malformed entries, counts events per component in `HashMap<String, u64>` and `Vec<ComponentSummary>`, formats reports via `Display` / `Debug` / `ByteWriter`, and streams output through `BufWriter` with explicit `IoErr` / `Utf8Err` handling.

## Step 1: Data Model, `Display`, and `Debug`

Every formatting target in Flurry (`File`, `BufWriter`, `String`, stdout `Writer`) implements `ByteWriter`, whose associated type `Err` captures any sink failure (`IoErr` for files, `AllocErr` for growable buffers). Implementing `Display` and `Debug` against a generic `W :- ByteWriter` lets our types format directly to files, strings, or stdout with zero intermediate allocation:

```flurry
use builtin.text.Utf8Err;
use std.collections.HashMap;
use std.fmt.{ByteWriter, Debug, Display, write_fmt}
use std.fs.{File, read_to_string}
use std.io.{BufReader, BufWriter, IoErr}
use std.path.{Path, PathBuf}
use std.prelude.*;

enum LogLevel {
    info,
    warn,
    err,
}

derive Clone, Copy, Eq, Debug for LogLevel;

impl LogLevel {
    pure fn parse(token: str) -> ?Self {
        when {
            token == "INFO" => LogLevel.info,
            token == "WARN" => LogLevel.warn,
            token == "ERROR" => LogLevel.err,
            else => null,
        }
    }
}

struct ComponentSummary {
    name: String,
    hits: u64,
}

impl Display for ComponentSummary {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where W :- ByteWriter
    {
        let _ = format;
        output.write_str("  ")!;
        output.write_str(self.name.as_str())!;
        output.write_str(": ")!;
        self.hits.as(Display).fmt(output)!;
        output.write_str(" events")
    }
}

impl Debug for ComponentSummary {
    fn write_debug(*self, output: *W) -> !W.Err void
    where W :- ByteWriter
    {
        output.write_str("ComponentSummary(name=")!;
        self.name.as_str().as(Debug).write_debug(output)!;
        output.write_str(", hits=")!;
        self.hits.as(Debug).write_debug(output)!;
        output.write_str(")")
    }
}
```

Notice two idioms from earlier chapters:

- Inside `fmt(*self, ...)` and `write_debug(*self, ...)`, `self` has type `*ComponentSummary`, so `self.hits` is `*u64` and `self.hits.*` reads the `u64` value.
- `output.write_str(...)!` and `write_fmt(...)!` propagate `!W.Err` cleanly without matching on intermediate errors.

## Step 2: Parsing Lines with `?T`, `let ... else`, and `return ... while`

Parsing a single log line borrows slices directly from the input `str`—no heap allocation happens until a valid component key is inserted into the map. Notice the explicit `&line` reachability qualifier on `pub fn parse_log_line`:

```flurry
struct ParsedLine {
    level: LogLevel,
    component: str,
}

pub fn parse_log_line(line: str) -> &line ?ParsedLine {
    let trimmed = line.trim();
    return null while trimmed.is_empty() or trimmed.starts_with("#");

    let (level_str, rest)? = trimmed.split_once(":") else {
        return null;
    }
    let level? = LogLevel.parse(level_str) else {
        return null;
    }
    let (component, _message)? = rest.split_once(":") else {
        return null;
    }
    return null while component.is_empty();

    ParsedLine { level: level, component: component }
}
```

Look how naturally `let ... else` and `return ... while` flatten validation:

- `trimmed.split_once(":")` returns `&trimmed ?Tuple<str, str>`.
- `return null while ...;` short-circuits invalid lines without deep `if` nesting.
- Because `ParsedLine` borrows `component: str` from `line`, the return type `&line ?ParsedLine` tells callers directly that the parsed component stays valid as long as `line` does.

## Step 3: Indexing with `HashMap`, `Vec`, and `std.fs.read_to_string`

Now let's read a file into a `String`, iterate over its lines, accumulate per-component counts in `HashMap<String, u64>`, and collect a sorted-ready `Vec<ComponentSummary>`. With the default allocator, `std.fs.read_to_string(path)` returns `![IoErr, Utf8Err] String`—both I/O errors and invalid UTF-8 appear directly in the error row:

```flurry
struct LogReport {
    info_count: u64,
    warn_count: u64,
    err_count: u64,
    skipped_lines: u64,
    components: Vec<ComponentSummary>,
}

pub fn index_log_file(path: Path) -> ![IoErr, Utf8Err] LogReport {
    let content = read_to_string(path)!;

    var info_count = 0u64;
    var warn_count = 0u64;
    var err_count = 0u64;
    var skipped_lines = 0u64;
    var counts: HashMap<String, u64> = HashMap<String, u64>.new();

    for line in content.as_str().lines() {
        let parsed? = parse_log_line(line) else {
            skipped_lines += 1u64;
            continue;
        }
        parsed.level match {
            .info => { info_count += 1u64; },
            .warn => { warn_count += 1u64; },
            .err => { err_count += 1u64; },
        }

        let key = String.from_str(parsed.component);
        let slot: *u64 = counts.entry(key).or_insert(0u64);
        slot.* += 1u64;
    }

    var components: Vec<ComponentSummary> = Vec<ComponentSummary>.new();
    for (name_ptr, count_ptr) in counts.iter() {
        components.push(ComponentSummary {
            name: name_ptr.*.clone(),
            hits: count_ptr.*,
        });
    }

    LogReport {
        info_count: info_count,
        warn_count: warn_count,
        err_count: err_count,
        skipped_lines: skipped_lines,
        components: components,
    }
}
```

Several L1 ownership and pointer mechanics are working together here:

- **`counts.entry(key).or_insert(0u64)`** returns `*u64` pointing directly into the map's bucket storage, so `slot.* += 1u64;` updates the count in place.
- **`counts.iter()`** yields `Tuple<*String, *u64>` without consuming `counts`; calling `name_ptr.*.clone()` constructs an owned `String` for each `ComponentSummary` while `count_ptr.*` copies the `u64`.
- **Deterministic cleanup on exit**: When `index_log_file` returns `LogReport`, both `counts` and `content` drop automatically in reverse declaration order (`counts`, then `content`). Because every `ComponentSummary.name` is an owned `String`, `LogReport` carries zero dangling references to `content`.

### Streaming Large Files with `BufReader`

When a log file is too large to load into memory at once, open a `File` and wrap it in `BufReader.new(file)` to read line by line while reusing a single `String` buffer:

```flurry
pub fn count_lines_streaming(path: Path) -> ![IoErr, AllocErr, Utf8Err] u64 {
    let file = File.open(path)!;
    var reader = BufReader<File>.new(file);
    var line = String.new();
    var total = 0u64;

    while true {
        line.clear();
        let bytes_read = reader.read_line(line.ref)!;
        break while bytes_read == 0usize;
        total += 1u64;
    }

    total
}
```

If `reader.read_line(line.ref)!` returns an error mid-file, `line` and `reader` (which owns `file`) drop automatically along the unwinding path, closing the OS file descriptor without leaking it.

## Step 4: Writing Reports with `PathBuf`, `BufWriter`, and Explicit `close()`

Writing a report combines `PathBuf` construction, `File.create`, `BufWriter.new`, and `write_fmt`. Notice the final `writer.close()!`: while `Drop` guarantees the inner `File` descriptor is closed on scope exit, `Drop.drop` returns `void` and cannot propagate flush or close failures. Calling `BufWriter.close(self)` consumes the writer, flushes remaining buffered bytes, and reports any flush `!IoErr` before dropping the inner `File` (use `writer.into_inner()!.close()!` when you also want to propagate OS `close()` errors from `File`):

```flurry
pub fn write_report(out_path: Path, report: *LogReport) -> !IoErr void {
    let file = File.create(out_path)!;
    var writer = BufWriter<File>.new(file);

    write_fmt(
        writer.ref,
        "Log Summary\nINFO: {}\nWARN: {}\nERROR: {}\nSkipped: {}\nComponents:\n",
        report.info_count.*,
        report.warn_count.*,
        report.err_count.*,
        report.skipped_lines.*,
    )!;

    let count = report.components.len();
    var i = 0usize;
    while i < count {
        if report.components.get_ref(i) is entry? do {
            entry.as(Display).fmt(writer.ref)!;
            writer.write_str("\n")!;
        }
        i += 1usize;
    }

    -- Consumes `writer`, flushes remaining buffered bytes, and propagates I/O errors.
    writer.close()!
}
```

## Step 5: Composing Paths and Eliminating Errors at the Boundary

At the application boundary, construct paths using `PathBuf`, inspect extensions with `Path`, and eliminate `![IoErr, Utf8Err]` with `! { ... }` using `IoErr.kind()` for portable diagnostics:

```flurry
fn run_indexer(log_dir: str, file_name: str) {
    var input_path = PathBuf.from_str(log_dir);
    input_path.push(file_name);

    let ext = input_path.extension() match {
        e? => e,
        null => "(none)",
    }
    println("indexing {} (ext: {})", input_path.as_str(), ext);

    let report = index_log_file(input_path.as_path())! {
        Utf8Err.IncompleteSequence { valid_up_to } => {
            eprintln("incomplete UTF-8 at byte {}", valid_up_to);
            return;
        },
        Utf8Err.InvalidByte { valid_up_to, error_len: _ } => {
            eprintln("invalid UTF-8 at byte {}", valid_up_to);
            return;
        },
        err => {
            if err.is_not_found() {
                eprintln("log file not found: {}", input_path.as_str());
            } else {
                eprintln("failed to read log ({}): {}", err.kind(), err);
            }
            return;
        },
    }

    let report_path = input_path.with_extension("report.txt");
    write_report(report_path.as_path(), report.ref)! {
        io_err => {
            eprintln("failed to write {}: {}", report_path.as_str(), io_err);
            return;
        },
    }

    println("wrote report to {}", report_path.as_str());
}
```

## What Comes Next

Part 2 completed the single-type systems foundation: affine values, pointers, reachability, `MemoryView` / `outcomes`, runtime purity, `BitVec`, `unsafe`, and host `std` I/O. Part 3 moves to **L2 — Generic Abstraction, Traits, Closures, and Runtime-Dependent Allocators**, starting with [Chapter 15](15-generics-and-where-clauses.md).

---

**Previous:** [13. Unsafe Boundaries, Unions, and C FFI](13-unsafe-boundaries-unions-and-c-ffi.md) · **Index:** [Tutorial Home](README.md) · **Next:** [15. Generics and where Clauses](15-generics-and-where-clauses.md)

**Authoritative References:**
- [`library/std/io/mod.fl`](../library/std/io/mod.fl)
- [`library/std/fs/file.fl`](../library/std/fs/file.fl)
- [`library/std/path/path.fl`](../library/std/path/path.fl)
- [`library/std/fmt/mod.fl`](../library/std/fmt/mod.fl)
- [`library/std/collections/hash_map.fl`](../library/std/collections/hash_map.fl)
- [Drop Elaboration and Automatic Cleanup](../docs/resource-management/drop-elaboration.md)

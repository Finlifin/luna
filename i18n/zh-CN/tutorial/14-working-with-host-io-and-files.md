# 14. 实战：文件 I/O、格式化与键值索引

**语言：** [English](../../../tutorial/14-working-with-host-io-and-files.md) · 简体中文

第 1 部分和第 2 部分系统介绍了日常语法、原生 `?T` 与 `!E T`、仿射所有权、指针、`MemoryView` 契约、运行时纯度阶梯以及 `BitVec`。本章作为综合实战，将这些能力串联成一个真实的宿主工具程序：一个日志文件索引器——用 `std.path` 解析路径，用 `std.fs` 和 `std.io` 读写文件，用 `std.collections.HashMap` 聚合统计，并通过 `Display`、`Debug` 和 `ByteWriter` 输出结构化报告。

## 问题定义：索引结构化日志文件

假设某服务按 `LEVEL:component:message` 的行格式写入日志：

```text
INFO:auth:session started
WARN:storage:retry scheduled
ERROR:auth:token expired
INFO:storage:compaction complete
ERROR:auth:invalid signature
```

我们要编写一个工具程序：使用 `std.path` 拼接与解析路径，解析日志行时对空行和格式错误行零堆分配，用 `HashMap<String, u64>` 与 `Vec<ComponentSummary>` 统计各组件事件数，通过 `Display` / `Debug` / `ByteWriter` 格式化报告，并借助 `BufWriter` 流式落盘，同时显式处理 `IoErr` 与 `Utf8Err`。

## 第 1 步：数据模型、`Display` 与 `Debug`

Flurry 中的所有格式化输出目标（`File`、`BufWriter`、`String`、标准输出 `Writer`）都实现了 `ByteWriter`，其关联类型 `Err` 负责承载目标端可能出现的错误（文件为 `IoErr`，可增长缓冲区为 `AllocErr`）。针对泛型 `W :- ByteWriter` 实现 `Display` 和 `Debug`，可以让自定义类型直接零中间分配地输出到文件、字符串或标准输出：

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

留意这里运用的两条前面章节的习惯写法：

- 在 `fmt(*self, ...)` 和 `write_debug(*self, ...)` 中，`self` 的类型是 `*ComponentSummary`，因此 `self.hits` 是 `*u64`，`self.hits.*` 读取 `u64` 值。
- `output.write_str(...)!` 与 `write_fmt(...)!` 直接向上传播 `!W.Err`，无需逐行拆包中间错误。

## 第 2 步：用 `?T`、`let ... else` 与 `return ... while` 解析日志行

解析单行日志时直接从输入 `str` 中借用切片——直到确认组件名有效并插入映射表之前，不发生任何堆分配。注意 `pub fn parse_log_line` 上显式标注的 `&line` 可达性限定符：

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

`let ... else` 与 `return ... while` 组合在一起，把多层校验压成了平直的直线逻辑：

- `trimmed.split_once(":")` 返回 `&trimmed ?Tuple<str, str>`。
- `return null while ...;` 在遇到无效行时直接短路返回，无需层层嵌套 `if`。
- 由于 `ParsedLine` 中的 `component: str` 借自 `line`，返回类型 `&line ?ParsedLine` 明确告知调用方：只要 `line` 保持有效，解析出的组件名切片就持续有效。

## 第 3 步：使用 `HashMap`、`Vec` 与 `std.fs.read_to_string` 构建索引

接下来将文件读入 `String`，逐行遍历，把各组件计数累计进 `HashMap<String, u64>`，并收集到 `Vec<ComponentSummary>` 中。在默认分配器下，`std.fs.read_to_string(path)` 返回 `![IoErr, Utf8Err] String`——I/O 失败与非法 UTF-8 都直接体现在错误行中：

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

这里协同发挥了多项 L1 所有权与指针机制：

- **`counts.entry(key).or_insert(0u64)`** 直接返回指向哈希表桶槽位的 `*u64`，因此 `slot.* += 1u64;` 可以原地累加计数。
- **`counts.iter()`** 产出 `Tuple<*String, *u64>` 而不消费 `counts`；调用 `name_ptr.*.clone()` 为每个 `ComponentSummary` 生成独立的 `String`，同时 `count_ptr.*` 复制 `u64`。
- **退出时的确定性清理**：`index_log_file` 返回 `LogReport` 时，`counts` 与 `content` 会按声明逆序自动清理（先 `counts`，再 `content`）。由于每个 `ComponentSummary.name` 都是独立的 `String`，`LogReport` 不携带任何指向 `content` 的悬垂引用。

### 使用 `BufReader` 流式读取大文件

当日志文件过大、不适合一次性装入内存时，可以打开 `File` 并包装为 `BufReader.new(file)`，复用单个 `String` 缓冲区逐行读取：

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

如果 `reader.read_line(line.ref)!` 在读取中途出错返回，`line` 与持有 `file` 的 `reader` 会沿错误退出路径自动清理，安全关闭操作系统文件描述符而不会泄漏。

## 第 4 步：使用 `PathBuf`、`BufWriter` 与显式 `close()` 写出报告

写出报告时结合了 `PathBuf` 构造、`File.create`、`BufWriter.new` 与 `write_fmt`。留意结尾的 `writer.close()!`：尽管 `Drop` 能保证离开作用域时一定会关闭 `File` 描述符，但 `Drop.drop` 返回 `void`，无法向上传播刷盘或关闭阶段的 I/O 错误。按值调用 `BufWriter.close(self)` 会消费所有权、刷新缓冲字节并报告刷盘阶段的 `!W.Err`，随后通过内部 `File` 的 `Drop` 关闭描述符（若还需要向上传播操作系统 `close()` 的错误，可改写为 `writer.into_inner()!.close()!`）：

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

    -- 消费 `writer`，刷新剩余缓冲字节并向上传播可能出现的 I/O 错误。
    writer.close()!
}
```

## 第 5 步：在边界处组合路径并消除错误

在应用顶层边界，用 `PathBuf` 组装路径、用 `Path` 检查扩展名，并通过 `! { ... }` 消除 `![IoErr, Utf8Err]`，借助 `IoErr.kind()` 生成跨平台一致的错误诊断：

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

## 下一步

第 2 部分完成了单类型系统编程的核心基石：仿射值、指针、可达性追踪、`MemoryView` / `outcomes`、运行时纯度、`BitVec`、`unsafe` 以及宿主 `std` I/O。第 3 部分将进入 **L2 — 泛型抽象、Trait、闭包与运行时依赖分配器**，从[第 15 章](15-generics-and-where-clauses.md)开始。

---

**上一章：** [13. unsafe 边界、union 与 C FFI](13-unsafe-boundaries-unions-and-c-ffi.md) · **目录：** [教程首页](README.md) · **下一章：** [15. 泛型与 where 子句](15-generics-and-where-clauses.md)

**权威参考：**
- [`library/std/io/mod.fl`](../../../library/std/io/mod.fl)
- [`library/std/fs/file.fl`](../../../library/std/fs/file.fl)
- [`library/std/path/path.fl`](../../../library/std/path/path.fl)
- [`library/std/fmt/mod.fl`](../../../library/std/fmt/mod.fl)
- [`library/std/collections/hash_map.fl`](../../../library/std/collections/hash_map.fl)
- [自动清理](../docs/resource-management/drop-elaboration.md)

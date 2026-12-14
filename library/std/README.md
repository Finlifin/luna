# std

`std.prelude` 显式导入，仅导出 `std` 自身核心类型与宏函数（不再重复导出 `builtin.prelude`）。底层平台适配统一通过包私有 `std.sys` 分派至 Linux / macOS / Unix / Windows / WASI / Freestanding WebAssembly（支持 x86/x86_64/arm/aarch64/riscv32/riscv64/wasm32/wasm64）；宿主 I/O 与线程原语不能在 comptime 或 reference interpreter 中执行。

| 入口 | 当前内容 |
| --- | --- |
| `std.collections` | `Vec<T, .A, .allocator>`、`VecDeque<T, .A, .allocator>`、`BinaryHeap<T, .A, .allocator>`、`HashMap<K, V, .A, .allocator>`、`HashSet<T, .A, .allocator>` 与消费迭代器（运行时依赖 allocator、零存储开销、ZST 支持、`!DecideAllocErr(alloc)` 默认方法 + `try_*` 显式失败、`Once`/`Drop`、`Clone`/`Eq`/`Debug`/`IntoIterator`/`Iterator`、`ByteWriter`/`Write`） |
| `std.string` | `String<.A, .allocator>`、`Utf8Err`（复用 `builtin.text.Utf8Err`；RFC 3629 UTF-8 校验与 `from_utf8_lossy`、`Drop`、`ByteWriter`/`Display`/`Debug`/跨 allocator `equals`/`cmp_ref`/`push_string`） |
| `std.ffi` | `NulErr`、`FromBytesWithNulErr`、`CStr`、`CString<.A, .allocator>` 与栈缓冲快路径 `with_cstr` |
| `std.io` | `Reader`、`Write`、`Seek`、`SeekFrom`、`ByteWriter`、`Stdin`（`stdin`）、`Cursor`、`BufReader`、`BufWriter`、`Writer`（stdout/stderr）、完整文本与字节缓冲读写（含安全 `Slice<u8>` 方法 `read_slice`/`write_slice`/`write_all_slice`）、`read_byte`、`IoErr` |
| `std.fmt` | 泛型 allocator 化的 `format<.A, .allocator>`、`format_debug<.A, .allocator>`、`format_into`（直接写入 `String` `ByteWriter`，零中间分配）、`write_fmt<W :- ByteWriter>`、`comptime_format`、`print`/`println`、`eprint`/`eprintln`、`{}`/`{key: value, ...}`（runtime `Display` 与 comptime `ComptimeDisplay`）与 `{format: .debug, ...}`（`Debug`） |
| `std.fs` | 仿射 `File`、打开/创建、读写与 `Seek`、显式关闭、`Drop`、目录与元数据操作及一次性辅助 `read`/`read_to_string`/`write_str`/`write_bytes` |
| `std.path` | `Path`、`PathBuf`、`main_separator`、`is_separator` |
| `std.env` | `var`/`var_alloc`、`current_dir`/`set_current_dir`、`temp_dir`、`EnvErr` |
| `std.time` | `Duration`、`Instant`、`SystemTime`、`Clock` 代数效应与 `with_system_clock` |
| `std.process` | `id()`、`ExitCode`、`ExitStatus`、`Stdio`、`Command<.A, .allocator>`、`Child`、`ChildStdin`/`ChildStdout`/`ChildStderr`、`Output<.A, .allocator>`、`CallerLocation`、`PanicStrategy`、`PanicInfo`、`set_panic_hook`、`panic`、`abort`、`exit` |
| `std.rc` | 单线程引用计数智能指针 `Rc<T, .A, .allocator>` |
| `std.sync` | `Send`/`Sync`、`Arc<T, .A, .allocator>`、`atomics`、无投毒锁与同步原语（`TryLockErr`、`Mutex`/`MutexGuard`、`RwLock`/guards、`Condvar`/`WaitTimeoutResult`、`OnceLock`/`OnceInitErr`、`LazyLock`、`Barrier`/`BarrierWaitResult`、`Semaphore`/`SemaphorePermit`）、allocator 参数化通道（`mpsc`/`mpmc`/`oneshot`/`broadcast`）与 `thread` |
| `std.task` | 任务与结构化并发（`TaskId`、`CancelErr`、`TaskErr`、`RuntimeErr`、`FutureState`、`TaskContext`、`CancelToken`、`Future`/`JoinHandle`/`TaskScope`/`AsyncCore`/`Select2`、`scoped`/`yield_now`/`sleep`/`join_pair`/`select_pair`/`race_pair`/`timeout`） |
| `std.runtime` | 底层延续与栈池原语：`TypedContinuation<Y, B>`（`Once`、`!Send`/`!Sync`）、地址稳定栈池（`StackPoolErr`、`StackSlot`、`StackPool`、`BoundedStackPool`、`GuardedStackPool`） |
| `std.net` | `AddrParseErr`、`NetErr`、`Shutdown`、`Ipv4Addr`、`Ipv6Addr`、`IpAddr`、`SocketAddrV4`、`SocketAddrV6`、`SocketAddr`、`ToSocketAddrs`、`TcpListener`/`TcpStream`/`UdpSocket`/`UnixListener`/`UnixStream`/`Incoming` |
| `std.mem` | `AllocErr`（已合并 `ReallocErr`）、`RawBlock`、`Allocator`、`SystemAllocator`（`default`）、`DefaultAllocator`、`Id`、`DecideAllocErr`、`is_default_allocator`、`deliver_alloc`、`FixedBufferAllocator`、`ArenaAllocator`、`Box<T, .A, .allocator>`、`Rc`、`Arc` 与 `Layout` |
| `std.os.linux` | Linux 原始系统调用包装，负 errno 结果 |
| `std.os.unix` | Unix/Linux 错误转换、EINTR 重试、EOF 转换与原始缓冲区读写 |

```flurry
use std.prelude.*;

fn greet() -> !std.io.IoErr void {
    println("你好，Flurry！")!;
    let answer: u32 = 42;
    println("answer = {}, ready = {}", answer, true)
}
```

公开入口为 `fn println(comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !std.io.IoErr void`、`fn format(comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !std.mem.DecideAllocErr(allocator) String<.A = A, .allocator = allocator>`（可选子句 `.A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default`，另有可恢复 `try_format`）、`fn format_into(target: *String<.A = A, .allocator = a>, comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !std.mem.DecideAllocErr(a) void`（另有可恢复 `try_format_into`）、泛型 `fn write_fmt(output: *W, comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !W.as(ByteWriter).Err void where W :- ByteWriter` 与编译期 `comptime fn comptime_format(comptime format: str, ...varargs: defer std.fmt.ComptimeParse(format)) -> str`（支持 `meta.ComptimeDisplay` 与 `meta.ComptimeDebug`）。
`{}` 与 `{key: value, ...}` 顺序借用消费一个实现 `Display` 的值（`{format: .debug, ...}` 选择 `Debug`），`{{` 和 `}}` 分别输出单个花括号。
参数数量、类型和格式选项在编译期检查。runtime `Display` 来自 `builtin.fmt`，`fmt(*self, output: *W, comptime .format: str = "")` 接收 `*W`，其中
`W :- builtin.fmt.ByteWriter`，返回 `!W.as(ByteWriter).Err void`；comptime `meta.ComptimeDisplay` 提供同名 `comptime fn fmt(self, .format: str = "") -> str` 用于 `std.fmt.comptime_format`。
std.io.Writer、File 与 Vec<u8, .A = A, .allocator = a> 都实现 ByteWriter；`value.ref.as(Display).fmt(file.ref)` 借用写入目标，
不转移关闭或释放责任。分配型容器通过运行时依赖的 `quote .allocator: lift *A` 区分身份而不增加本体存储开销。泛型 writer 无需 Clone/Copy，也不必使用 std.io.IoErr。
IEEE 浮点支持 runtime 的最短往返十进制与固定 `precision`/`sign`/对齐选项；位置与命名格式化参数仍未实现。

`std.fmt.FormatPlan.parse` 已提供 comptime 格式扫描，支持 `{}`、`{key: value, ...}`、`{format: .debug, ...}`、`{{`、`}}`，
保留原文 UTF-8 字节区间并报告错误偏移。`std.fmt.Parse(format)` 使用扫描结果构造逐项带 `Display` 或 `Debug` 约束的变参类型描述，
`Display` 选项字符串原样传给具体类型的实现自行解析。详见
[`fmt/README.md`](fmt/README.md)。

静态文本字面量仍为 `str`；`std.fs.File` 已同时支持运行时 `str` 路径（`open_str`/`create_str`/`open_with_flags`）与编译期路径参数，`String.as_str`、`std.path.{Path, PathBuf}`、`std.env`、`std.process.{Command, Child, Output}`、`std.simd`、`std.sync.{Send, Sync, Arc, Mutex, RwLock, Condvar, channel, thread}` 与 `std.net` 均已落地；`std.sync.stm` 暂缓待定稿。`Layout` 不执行分配。

公开模块在 `lib.fl` 组织，各子模块直接位于对应目录模块 `asm/`、`cmp/`、`collections/`、`env/`、`ffi/`、`fmt/`、`fs/`、`hash/`、`hint/`、`io/`、`mem/`、`net/`、`path/`、`platform/`、`process/`、`runtime/`、`simd/`、`string/`、`sync/`、`sys/`、`text/` 与 `time/` 下。

演示入口：在仓库根目录执行 `python3 -B development/demo_println.py`。
此入口编译并运行 Linux 原生的异构变参演示。源码见
[`host-println.fl`](../../development/examples/host-println.fl)。

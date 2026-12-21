---
name: flurry-programming
description: >-
  Write, refactor, optimize, debug, and review idiomatic Flurry (`.fl`) code
  instead of "C with impl". Use whenever creating, editing, optimizing, or
  reviewing Flurry source files in `library/`, `packages/`, `ecosystem/`,
  `tests/`, `tmp/`, or any `.fl` project, or when eliminating raw-pointer
  C-isms, improving robustness, completeness, resilience, performance,
  maintainability, composability, readability, or conciseness.
---

# 通用 Flurry 编程指南（`flurry-programming`）

本 skill 用于写出**地道、现代、零开销且高可靠**的 Flurry 代码，彻底根治 AI 常见的「C with `impl`」惯性（滥用裸 `usize` 地址算术、魔法哨兵、手写移位掩码、冗长 `match`/`while` 样板、自由 C 函数、泄漏 `!AllocErr`、静默吞错、忽视标准协议与编译期能力）。

涉及**对外接口、类型建模、trait/effect 体系、分配器签名、模块拆分与三层生态设计**时，配合使用 [`flurry-api-design`](../flurry-api-design/SKILL.md)。权威语义以 `docs/` 与 `AGENTS.md` §5 为准（`flurry_tutorial/` 非权威）。

---

## 1. 五个核心心智转换（告别 C with `impl`）

1. **把不变量前移到类型与编译期，而不是写进注释和魔法值**
   用 `enum` / 分组变体 / `^attrs.layout.discrete_tag` 模式枚举、`?T` + `OptionCase`、`^attrs.packed.{bit,byte}`、`impl Linear`、`pure comptime fn` 烘焙常量与真 `meta.reflection` 替代魔法哨兵（`-1` / `u64::MAX`）、注释里的 C union、硬编码偏移和手写 256 字节表。
2. **用表达式与声明式控制流压平嵌套，而不是 C 式状态变量与 `if`/`match` 金字塔**
   优先 `let x? = expr else { ... }`、`return expr while cond;`、`break while cond;`、`! { ... }`、`.use(handler)!`、`when { ... }`、`cond.select(a, b)`、`for i in 0usize..n` 与表达体函数 `fn f(...) -> T = expr;`；主体缩进尽量不超过 2–3 层。
3. **语义可见的位与字节表达优先于手写位运算**
   位字段用 `^attrs.packed.bit`，位拼接/切片用 `'bitvec` + `++` + `[lo..hi]`，协议字节/词法分类用 `discrete_tag` `pattern enum`；让编译器 `bitvec_opt` 与匹配自动机直接看见精确位关系并合成最优指令。
4. **严格隔离 `unsafe`、显式管理资源与分配失败**
   普通代码用 `Slice<T>`、`*T`、`str.ptr()`、`NonNull<T>`、`MaybeUninit<T>`、`CowStr` 和 `impl Drop` / RAII guard；严禁手写 `str_raw_addr` 猜胖指针布局或用 `usize` 算术绕过可达性；分配路径走 `DecideAllocErr(alloc)` + `deliver_alloc<alloc>`，绝不用 `let _ = ...` 静默吞错。
5. **用 Flurry 的协议、效应与元编程做组合，而不是复制粘贴**
   优先复用 `std` / `builtin` 原语（`std.text.utf8`、`std.ffi.c.{StaticLink,DynamicLink}`、`std.simd`、`?T`/`!E T` 组合子），把属于类型自身的操作放进固有 `impl`，为容器/值类型实现标准 trait（`Clone`/`Copy`/`Eq`/`Ord`/`Hash`/`Debug`/`Display`/`Iterator`/`Index`/`Drop`）和 `ecosystem/` 协议，用 `derive fn` / `effect` / `template fn` 消灭结构性重复。

---

## 2. 不可妥协的 Flurry 语法与语义红线

写每一行 `.fl` 前必须遵守（完整速查见 [references/syntax-and-traps.md](references/syntax-and-traps.md)）：

| 陷阱来源（Rust / C / Zig 习惯） | 正确 Flurry 写法 | 严禁写法 |
|---|---|---|
| 路径、注释、逻辑运算 | `a.b.c`、`-- 行注释`、`{- 块注释 -}`、`and`/`or`/`not` | `::`、`//`、`/* */`、`&&`、`\|\|`、前缀 `!` |
| 可选与错误类型 | 原生 `?T`、`null`、`!E T`、`![E1, E2] T`、`error E.Var` | `Option`/`Some`/`None`、`Result`/`Ok`/`Err` |
| 块表达式 vs 空对象 | 显式块用 `do { ... }`；`{}` 始终是空 `meta.Object` | 裸 `{ ... }` 当表达式块、多定义 `EMPTY_OBJ = {}` |
| 块尾分号 | 以 `}` 结尾的语句/定义**不写**分号 | `};`（如 `match { ... };`、`struct { ... };`） |
| 中缀运算符空白 | `+ - * / % < > <= >=` 作二元中缀时**两侧都留空格** | `a+b`、`a<b`（紧贴会解析为泛型/一元负号） |
| 结构体构造 vs 模式 | 构造**必须全名** `Point { x: x, y: y }`；模式可缩写 `{ x, y }` | 构造时写字段简写 `Point { x, y }` |
| 跳转守卫 vs 模式守卫 | `return x while cond;`、`break while cond;`；模式用 `pat if cond` | `return x if cond;`、`break if cond;` |
| `if`/`while` 末尾 `!` 或结构体 | 括号划界：`if (check()!) { ... }`、`if (s matches .v { a: _ }) { ... }` | `if check()! { ... }`（`! {` 会被吃成错误消除块） |
| `where`/`requires` 换行大括号 | `where`/`requires` 另起一行时，函数体 `{` **也必须另起一行对齐** | `where T, requires T :- Eq {` |
| 命名规范 | 错误 `PascalCaseErr` + `PascalCase` 变体；普通枚举 `snake_case` 变体；返 `Type` 的函数 `PascalCase` | `JsonError`、`AllocErr.out_of_memory`、`Msg.Quit`、`decide_alloc_err` |
| 绑定与指针 | `let`/`var` 必有初始值；`let` 不冻结字段/所指目标；取址 `x.ref`、解引用 `x.*` | `var x: u32;`、`&x`、`*x` |
| 聚合析构与 `pub fn` 借用 | 字段/元组/数组**逆序** `Drop`；`pub fn` 返回视图**必须显式写 `&...`** | 假设正序析构、省略 `pub fn` 的 `&self.buffer()` |
| 内置边界与导入 | `use std.prelude.*;` 显式导入；**禁止 `pub use A.*;`**；禁止在六个内置包绑定层外写 `'builtin`；官方属性一律 `^attrs.*` | `pub use m.*;`、业务代码写 `.u8'builtin` 或裸 `__flurry_*` |

---

## 3. 九大工程维度的惯用写法转换

### 3.1 可读性与简洁度：扁平控制流与高表达力组合子

- **可反驳解包优先 `let ... else`，杜绝 5 行 `match` 壳**：
  ```flurry
  -- 推荐
  let fd? = self.read_fd.* else { return error PtyErr.Closed; }
  let (cp, step)? = unsafe { decode_utf8_step(p, rem) } else { return null; }
  ```
- **前置守卫优先 `return expr while cond;` / `break while cond;`**，避免单句 `if { return ...; }` 与多余临时变量。
- **三条及以上分支的写法铁律**：
  - **三条或三条以上独立布尔条件分支要求用 `when { ... }`**，杜绝 `if ... else if ... else if ...` 阶梯；
  - **各分支 scrutinee 一致时（如判断同一值/枚举/范围/模式视图）要求用 `scrutinee match { ... }`**（善用范围 `32u8..=126u8`、`or` 模式与前导点 `.variant`），不要拆成多条 `if raw == N` 或重复写 `when { x == ... => ... }`。
- **简单值三元优先 `cond.select(a, b)`**（注意当前 `bool.select` 在 `builtin` 中尚未标 `pure`，`pure fn` 内仍用 `if/else`）；单表达式小方法可用表达体 `pub fn is_empty(*self) -> bool = self.raw_len.* == 0usize;`。
- **固定大小数组初始化用 `Array<T, N>.from_repeat(val)` / `from_fn` / `try_from_fn`**，不要手写 32/64 个重复的 `[0u8, 0u8, ...]`。
- **善用 `?T` / `!E T` 内置方法**：`.unwrap_or(...)`、`.unwrap_or_else(...)`、`.is_some()`、`.map(...)`、`.and_then(...)`、`.ok_or(...)`、`.contains_err(...)`，不手写 `match { _? => true, null => false }`。
- **错误处理优先 `!`、`! { ... }` 与可复用 `.use(adaptor)!`**：
  - 局部转换：`let v = parse(s)! { _ as e => return error e.into_app_err(), };`
  - 跨调用复用：定义零大小 `impl HandleError<SrcErr, !DstErr T> for Adaptor where T` + `pub const adaptor`，调用处链式 `.use(adaptor)!`（详见 `packages/json_kit/src/errors.fl`）。
- **直接点调用，消除冗余 `.as(Trait)`**：仅在同名多 trait 消歧、参数化 trait（`x.as(Serialize<.json>)`）、关联类型/规格视图投影（`W.as(ByteWriter).Err`）或 `newtype` 视角（`w.as(LocalWord)`）时显式写 `.as(...)`。
- **循环优先 `for i in 0usize..len` 或 `for item in iter`**；仅当步进非单调（如解析器跳字节、多指针归并）时使用 `while`，并用 `i += 1usize`（确需回绕才用 `i +%= 1usize` / `wrapping_add`）。

### 3.2 健壮性与完备性：类型建模、位协议与安全边界

- **消灭魔法哨兵与「注释里的 union」**：
  - 紧凑空值句柄：用 `impl OptionCase for MyId`（如 `PtyFd` 以 `-1`、`NodeId` 以 `u32.MAX`、`c.Ptr<T>` 以 `0` 为 niche），获得 4/8 字节无 tag 的 `?MyId`。
  - 互斥状态：用 `enum Slot<K, V> { occupied { ... }, vacant { next_free: ?NodeId } }` 替代在注释里复用字段。
- **位级协议与标志位**：
  - 标志位集合：用 `^attrs.packed.bit struct CellAttrs { bold: bool, dim: bool, ... }`（1 字节，直接按字段名读写，禁止用 `+` 拼 POSIX 位标志！）。
  - 字节/码点/指令分类：用 `^attrs.layout.base_type(u8)` + `^attrs.layout.width(8)` + `^attrs.layout.discrete_tag` `pattern enum` + 分组变体 `ws.{ tab = 0x09, ... }`；完备覆盖用安全 `b.as(Utf8Byte)`，部分覆盖用安全 `AsciiHexByte.try_from(b)`（返回 `?AsciiHexByte`），替代手写 256B LUT 与十进制 ASCII 魔法数。
  - 位段拼拆：用 `'bitvec`、`++`、`[lo..hi]` 替代 `* 4294967296`、`/ 65536 % 256` 或手写移位掩码。
- **`unsafe` 最小化与 FFI 卫生**：
  - 绝不复制粘贴 `str_raw_addr` 猜胖指针布局（用 `s.ptr()` / `s.len()`），绝不硬编码元素步长 `<< 3`（用 `Slice<T>` / `Type.size_of(T)` / `builtin.mem.stride_of(T)`）。
  - C 结构体覆盖用 `^attrs.packed.byte` + `raw_read` 替代手算字节偏移；动态/静态 C 库优先用 `std.ffi.c.{DynamicLink, StaticLink}` + `c.Ptr<T>` / `c.ConstPtr<T>` + `std.ffi.with_cstr`。
  - 每个 `unsafe` 块须缩到最小必要范围，并在紧邻注释中写明所依赖的不变量（如 UTF-8 有效性、容量冗余、对齐/非重叠前提）。
- **用 Pattern View Trait 类型化访问 DOD / 池化数据结构**：对于扁平 SoA 或池化句柄（如带 `quote` 归属的 IR/AST 节点 ID、自定义集合），实现 `VariantPatternView` / `StructPatternView` / `ListPatternView`（及适用时的 `Stable*` 协议），让调用方直接用类型安全的 `match` 解构节点，避免在业务层遍地手解 tag 数组与 `extra_slice` 偏移。
- **真反射，拒绝「假反射」**：编写泛型属性/字段处理或 `derive fn` 时，使用 `meta.reflection.{struct_field_names, struct_field_types, struct_field_attributes, ...}` + `inline for`，遇到未知或类型不匹配的字段/属性时在编译期用 `meta.compilation.err(...)` 立即拒绝，绝不手写 20 个 `inline if has_field` 静默吞掉拼写错误。

### 3.3 鲁棒性与资源安全：异常安全、分配纪律与线性义务

- **资源所有权闭环**：OS fd、子进程、GPU/FFI 句柄、堆内存全部封装为拥有型 `struct` + `impl Drop`；对于「不可丢弃也不可复用」的协议凭证（加密 nonce、chunked 终止符、trace span），实现 `impl Linear` 让编译器静态杜绝漏收尾与重放。
- **中途早退不破坏不变量**：构造部分初始化结构体或在容器中临时移出节点时，使用小型 RAII guard（`Drop` 自动清理/归还）替代在每个 `!` 分支手写重复清理，避免早退留下半毁状态。
- **不静默丢弃错误**：禁止无理由写 `let _ = fallible_op();` 或 `! { _ => {} }` 吞掉 OOM/IO/写回失败；若确属有意忽略（如日志输出或关闭阶段最佳努力），简短注明理由。
- **分配型代码遵循 `DecideAllocErr` 范式**：核心逻辑可拆成私有 `fn foo_alloc(...) -> !AllocErr T`，公开入口一行转发 `deliver_alloc<alloc>(self.foo_alloc(...))`（参见 `library/std/string/cow.fl:113-126`），杜绝在调用处复制粘贴十几份 `inline if Id<alloc> == Id<DefaultAllocator.default>`。
- **解析与外部输入防御**：递归解码/解析统一带 `.max_depth: usize = 64usize` 守卫；尺寸/偏移计算用 `checked_add`/`checked_mul`，不拿 `wrapping_*` 掩盖缓冲区越界。

### 3.4 性能、可维护性与可组合性

- **热点零分配与零拷贝**：优先返回借用视图（`&input str`、`Slice<T>`、`std.string.CowStr`）并提供复用调用方缓冲区的 `*_into` 接口；避免在热循环里每次创建多个临时 `Vec` 或用 `remove(0)` 做 O(N²) 队列弹出。
- **编译期前移与快慢路径隔离**：常量表、协议帧字（SWAR `u64`）与固定字节预算用 `pure comptime fn` 在编译期烘焙；热路径用紧凑寄存器游标 + `inline if W == FastSink` 静态特化 + 短串 SWAR / 长串 `std.simd`（按 `build.target.has_feature` 分派）；扩容、转义与罕见错误抽到 `^cold` / `^inline_never` 独立函数（详读 [references/performance-and-lowlevel.md](references/performance-and-lowlevel.md)）。
- **状态机 vs 代数效应**：多步交互/流式推送/协程控制流优先评估 `effect` / `^attrs.effects.direct_passing` / `BoundedStackPool` 协程（如 `tmp/silver_term/src/controller.fl`），减少手工维护巨大状态机枚举与上下文传参。
- **模块化与零孤岛**：拆清 `lib.fl`（仅显式 `pub use`）、`errors.fl`、`types.fl` 与各子职责模块；与类型强绑定的方法放固有 `impl`，不写 10 参数自由 C 函数；大型 `impl` 用包私有 `impl:name` + `impl use submod.name;`（被字段或局部名遮蔽时用前导 `.`）拆分；对外类型补齐标准 trait 与对应 `ecosystem/` 协议。

---

## 4. 写完即检：九维自检清单

提交或交付 Flurry 代码前，逐项快速核对：

- [ ] **健壮性**：无多余 `unsafe` / 裸 `usize` 算术 / 胖指针布局猜测；所有句柄有 `Drop` 或 `Linear`；`pub fn` 借用返回均带精确 `&...`；位标志用 `^attrs.packed.bit` 或位运算（绝不用 `+`）。
- [ ] **完备性**：无魔法哨兵（`-1` / `u64.MAX`）；`match` 与 `pattern enum` 覆盖所有合法与非法边界；反射/属性检查对未知或错类型输入用 `meta.compilation.err` 报错。
- [ ] **鲁棒性**：无静默 `let _ =` 吞错；早退路径不破坏容器/初始化不变量；分配入口遵循 `DecideAllocErr` / `deliver_alloc`；递归输入有深度上限；尺寸计算防溢出。
- [ ] **性能**：热路径无不必要临时分配与拷贝；提供 `*_into` 或 `CowStr`/借用视图；常量表/帧字在 `comptime` 烘焙；冷慢路径已与热循环隔离。
- [ ] **可拓展性**：未硬编码 `SystemAllocator`；可扩展策略/上下文采用 allocator 子句、trait/`derive fn` 或 `effect`/`direct_passing`。
- [ ] **可维护性**：无单体巨文件与多参数自由 C 函数；无裸十进制 ASCII 魔法数；注释与真实实现一致（无「假反射」或漏标 `^attrs.packed.byte`）。
- [ ] **可组合性**：已实现适用的标准 trait（`Clone`/`Copy`/`Eq`/`Ord`/`Hash`/`Debug`/`Display`/`Iterator`/`Index`/`OptionCase`）与对应 `ecosystem/` Tier 2 协议；高阶回调接受 `%c fn(...)`。
- [ ] **可读性**：控制流扁平（嵌套 ≤ 3 层），三条及以上独立条件分支已用 `when`、同 scrutinee 分支已用 `match`，善用 `let? else`、`return ... while`、命名默认参数与清晰 `{- ... -}` 块注释。
- [ ] **简洁度**：无冗余 `.as(Trait)`、无重复 `match { v! => v, error e => ... }`、无手动 `while i < n` 计数样板、无重复 `Id<alloc>` 分支。

---

## 5. 本地验证闭环

优先使用仓库已编译的 `luna`（如 `./target/release/luna`）或通过 `development/check.py` 调用，遵守 `AGENTS.md` §6 的资源与格式化规范：

```sh
# 1. 类型与资源检查（单文件或包）
./target/release/luna check path/to/pkg --sysroot library

# 2. 原生 LLVM 测试执行（验证真实运行行为，含自定义分配器与边界拒绝/错误路径）
./target/release/luna test path/to/pkg --sysroot library

# 3. 格式化与格式检查（遵循仓库 flurryfmt.fl）
./target/release/luna fmt path/to/pkg
./target/release/luna fmt --check path/to/pkg

# 4. 可选：构建/运行目标或查看 AST/HIR/LLVM/汇编（注：纯 FCU 架构已退役旧 `analyze`/`dump --emit iir`）
./target/release/luna build path/to/pkg --sysroot library
./target/release/luna dump path/to/file.fl --emit ast --sysroot library
```

涉及构建 `luna` 编译器本身时，统一走 `python3 -B development/cargo.py` 或 `python3 -B development/check.py`（严禁裸跑并行 `cargo`）。

---

## 6. 延伸参考（按需读取）

- [references/anti-patterns-and-rewrites.md](references/anti-patterns-and-rewrites.md) — 针对本仓实测的「C with `impl`」反模式与逐项地道 Flurry 改写对照。
- [references/performance-and-lowlevel.md](references/performance-and-lowlevel.md) — SOTA 性能模式、BitVec/模式枚举超优化友好写法、SIMD/SWAR 与安全 FFI 手册。
- [references/syntax-and-traps.md](references/syntax-and-traps.md) — Flurry 语法速查、全部 `'view` 与官方 `^attrs.*` 清单、以及当前编译器阶段性注意点。
- 设计库接口、trait/effect 架构与三层生态边界时，阅读 [`flurry-api-design`](../flurry-api-design/SKILL.md)。
- 构建高吞吐 SoA/池化/零拷贝/IR/引擎等面向数据（DOD）架构时，阅读 [`flurry-dod-programming`](../flurry-dod-programming/SKILL.md)。

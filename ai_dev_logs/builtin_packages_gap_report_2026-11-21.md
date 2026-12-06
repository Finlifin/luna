# 六大内置包（`builtin` / `meta` / `attrs` / `build` / `std` / `verification`）欠缺内容调研报告（2026-11-21）

> 调研者：hydrogen（仅分析与盘点；依据 `library/` 源码、`library/STRUCTURE.md`、`library/README.md`、`docs/` 正式设计文档及 `AGENTS.md` 规范逐包核对）

## 总览

目前六个内置包共有 **72 个 `.fl` 源码文件（约 12,343 行）** 与 **22 个仅有 `README.md` 的占位／未实现子目录**。整体呈“核心通路已有原型，但系统级／元编程／编译期工具／验证接口存在大面积留白”的状态：

| 包 | 已有 `.fl` 文件数（行数） | 仅 README 占位目录数 | 核心成熟度评估 |
| --- | --- | --- | --- |
| `builtin` | 19（4,581 行） | 1 | 核心原语、资源、迭代、比较、math 已接通；Capabilities、通用 Clone、异构错误行、文本资源证明、部分协议待补 |
| `meta` | 26（4,644 行） | 8 | List/Object/Integer/Struct&Enum&Newtype Builder/部分反射/comptime math 已接通；AST/CMTT/宏/诊断/编译器管线/通用类型查询/fn-trait-impl builder 全空 |
| `attrs` | 7（50 行） | 3 | 仅 5 个基础构造器（`abi`/`metadata`/`comptime_phase`/`packed`/`direct_passing`）；`derivation.default` 导出受阻，编译策略与 quoted arm 属性全空 |
| `build` | 5（73 行） | 5 | 仅只读配置观察（`mode`/`target`/`package_metadata`）；包描述、目标描述、构建任务、生成产物登记、构建工具全空 |
| `std` | 14（2,993 行） | 5 | `Allocator`/`Box`/`Vec`/`String`/`File`/基础 `Writer`/`fmt` 已接通（Linux x86_64）；`Reader` 缓冲、浮点格式化、`Map`/`Set`/Arena、进程/时间/同步/效应 runtime/非 Linux 平台全空 |
| `verification` | 1（2 行） | 0 | 仅保留包身份与空 `prelude`（按当前决策暂缓高级 API） |

---

## 一、`builtin` 包欠缺内容

已有源码：`primitives.fl`、`bindings.fl`、`mem_impl/raw.fl`、`numeric/`、`protocols/`、`text_impl/`、`types/`。

### 1.1 未实现目录与协议空缺
1. **`builtin/protocols/capabilities/`（仅 README，无 `.fl`）**
   - 依据 `docs/algebraic-effect-and-delimited-continuation/` 与 `library/builtin/protocols/capabilities/README.md`：需通过 trait 协议与 elaboration 连接 capability（不引入 `handles` 签名），目前完全未实现。
2. **资源与克隆协议缺口（`protocols/resources.fl`、`protocols/native_resources.fl`）**
   - `native_resources.fl` 仅为 `T :- Copy` 的 `?T` 和 `!E T` 实现了 `Clone`/`Copy`（依赖按位复制）。
   - **缺失**：非 `Copy` 但实现 `Clone` 的 `?T` 与 `!E T` 的借用重建实现；以及对**异构错误行（heterogeneous error rows）**的通用 `Once` / `Clone` / `Copy` 实现（`library/README.md:124-125`）。
   - `Once` 目前仅由 `impl Once for T where T {}` 提供通用声明，`Clone` 仅覆盖基础标量与 `*T`。
3. **迭代协议与容器适配缺口（`protocols/iterator.fl`、`library/README.md:119-120`）**
   - 已有 `inline fn iterate` + `emit_item<T>` 及 `Map`/`Filter`/`FilterMap`/`FlatMap`/`Flatten`/`Inspect`/`Take`/`Skip`/`TakeWhile`/`SkipWhile`/`Scan`/`IntersperseWith`/`Chain`/`fold`/`try_fold`/`find`/`find_map` 等。
   - **缺失**：旧版 `Vec` 占位迭代器移除后，通用容器借用／消费迭代适配器与更多常见适配器（如 `zip`、`enumerate`、`rev` / 双向迭代等）尚未补齐；且含指针累加器的 `fold` 及含指针返回值的 `find`/`find_map` 在未完全内联展开路径上仍受限于缺乏写回／caller-relative provenance 摘要。
4. **格式协议 `builtin.fmt` 缺口（`protocols/formatting/README.md`）**
   - 仅有 `Display`（`bool`、整数、`char`、`str`）与单字节 `ByteWriter`。
   - **缺失**：`Debug` trait、格式选项（对齐／宽度／精度／进制）、浮点 `Display` 实现、批量字节写入进度契约。
5. **原生文本 `str` 资源证明阻塞（`library/STRUCTURE.md:23-24`、`text_impl/bytes.fl`）**
   - `TextBytes` 虽已绑定，但运行时 `str` 的 backing-region 资源证明仍受阻塞（对应 `development/repros/native-text-method-provenance.fl`）。
6. **半精度浮点转换与全量 math 域（`library/builtin/README.md:23,32`）**
   - `f16`/`bf16` 的 `numeric/conversions.fl` 数值转换仍未接通；`math_intrinsics.fl` 中除分类函数、`abs`/`copysign`/`min`/`max`/`floor`/`ceil`/`trunc`/`round`/`roundeven`/`sqrt`/`ldexp`/`fma` 外，其余数学函数（如 `sin`/`cos`/`exp`/`log`/`pow` 等）的浮点运算域仍限于 `f32`/`f64`。

---

## 二、`meta` 包欠缺内容

已有源码：`lib.fl`、`bindings.fl`、`data/`、`definitions/`（`structs.fl`/`enums.fl`/`newtypes.fl`/`fields.fl`）、`numeric/`、`reflection/structure.fl`、`text_impl/`、`types/equality.fl`。

### 2.1 八个完全未实现的子领域（均只有 `README.md`，无 `.fl`）
1. **`meta/ast/`**：token、span、expr、pattern、statement 等语法层 AST 对象与来源边界接口。
2. **`meta/code/`**：CMTT 代码组装公开库接口（quoted expr/pattern/arm、runtime 上下文、卫生组装；两阶段 rank-1 契约）。
3. **`meta/macros/`**：语法组合、解析片段与构造宏（`docs/macro/construction-macro.md`、`template-macro.md`）。
4. **`meta/compilation/`**：受检 IR handle、pass、pipeline projection 与产物接口。
5. **`meta/diagnostics/`**：生成代码的来源链、多位置诊断与错误报告接口。
6. **`meta/runtime/`**：编译期任务到宿主执行的桥接接口（与 `std.runtime` 目标程序效应 runtime 分离）。
7. **`meta/types/`**（除 13 行的 `equality.fl` 和 2 行的 `bindings.fl` 外均为空）：类型关系查询与受控证据接口（需保留 `Unknown`，不可将未决状态判为 `false`）。
8. **`meta/reflection/` 残缺**：仅有 `structure.fl`（struct 字段与 enum variant 路径／形状／字段反射、newtype 表示）。
   - **缺失**：函数签名／参数／返回／效应／子句反射、trait 与 impl 反射、模块成员反射、类型布局／对齐／大小反射（`docs/type/reflection-and-layout.md`）。

### 2.2 `meta/definitions/` 与 `meta/data/` 缺口
- **`meta/definitions/`**：仅有 `StructBuilder`、`EnumBuilder`、`NewtypeBuilder`；**缺失 `FnBuilder` / `TraitBuilder` / `ImplBuilder` / `TypealiasBuilder`**，无法在编译期完整构造可调用声明与 trait 实现。
- **`meta/numeric/`**：同 `builtin/numeric`，半精度之外的更多高精度／溢出检查接口与复数／向量数学未覆盖。
- **`meta/data/list.fl` / `object.fl`**：基础列表与有序 `Object` 查询编辑已有，但 `ComptimeOrd` 仅覆盖 `List<T>` 及标量，其余复合类型与映射（`Map`）／集合（`Set`）编译期数据结构尚未提供。

---

## 三、`attrs` 包欠缺内容

已有源码：`lib.fl`、`bindings.fl`、`calling_convention/constructors.fl`（`abi`）、`metadata_impl/constructors.fl`（`metadata`）、`staging/phase.fl`（`comptime_phase`）、`layout_impl/constructors.fl`（`packed`/`packed_layout`）、`effects_impl/strategy.fl`（`direct_passing`）。

1. **未实现子目录（仅 README）**：
   - **`attrs/compilation/`**：pipeline 与编译策略属性构造（如优化／内联／目标策略属性）。
   - **`attrs/quote_fn_template/`**：quoted arm 的模板、上下文与穷尽性相关属性元数据。
2. **`attrs/derivation/` 导出受阻**：
   - 编译器已消费 `{ derivation_default: bool }`，但规范入口 `attrs.derivation.default` 因 `default` 目前是词法保留关键字，无法在成员位置声明，导致该公开入口至今未导出（`library/attrs/derivation/README.md`）。
3. **消费者侧未完全打通**：
   - `attrs.abi(.c)` 等虽可构造与检查属性对象，但**函数 ABI 降码消费者尚未接线**，普通 NIR 编译仍直接拒绝带 `abi` 属性的函数（`library/attrs/README.md:44-45, 77`）。
   - 对照 `docs/comptime/attribute.md`，通用属性组合／校验／目标限定（如函数、结构体、字段、模块级常用标准属性）仍非常稀疏（全包 `.fl` 合计仅 50 行）。

---

## 四、`build` 包欠缺内容

已有源码：`lib.fl`、`bindings.fl`、`info/mode.fl`、`info/target.fl`、`info/package.fl`（只读观察 `mode`、`target`、`package_metadata`）。

五个核心构建子领域**全部为空（仅 README，无 `.fl`）**：
1. **`build/package/`**：包来源、依赖别名、模块输入的声明与描述接口。
2. **`build/targets/`**：host / device 构建目标描述与 pipeline 选择接口（目前只有 `info/target.fl` 的只读观察）。
3. **`build/tasks/`**：构建任务输入、输出产物、依赖图、缓存与失败传播接口（对接 `luna` 单二进制构建层）。
4. **`build/generated/`**：生成源码、配置模块与工具产物的登记接口（保留来源与失效依赖）。
5. **`build/util/`**：构建脚本工具（路径、外部工具调用、环境变量与文件操作，副作用需进入构建依赖）。
6. **`build.prelude` 目前为空**（`library/build/lib.fl:6`）。

---

## 五、`std` 包欠缺内容

已有源码：`mem_impl/`（`allocator.fl`、`boxed.fl`、`layout.fl`）、`collections_impl/vec.fl`、`string_impl/string.fl`、`fmt_impl/`（`parse.fl`、`arguments.fl`）、`fs_impl/file.fl`、`io_impl/`（`errors.fl`、`writer/mod.fl`）、`platform/`（`linux.fl`、`unix.fl`）。

> 注：`Box`、`Vec`、`String` 与 `format` 已按最终设计迁移至运行时依赖类型 allocator 范式（`.A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref`），错误类型均采用 `PascalCase + Err`（`AllocErr`、`ReallocErr`、`IoErr`、`Utf8Err`、`FormatErr`）。

### 5.1 完全未实现的子领域（仅 README，无 `.fl`）
1. **`std/process/`**：子进程启动、退出码、等待、管道与资源契约。
2. **`std/time/`**：单调时钟、系统时间、Duration / Instant 接口。
3. **`std/sync/`**：线程、互斥锁、读写锁、原子操作、通道与跨线程共享／同步契约。
4. **`std/runtime/`**：目标程序的代数效应 runtime 与 stack pool 封装。

### 5.2 已有领域的功能缺口
1. **`std/collections_impl/`**：仅有 `Vec` 与消费迭代器 `VecIter`；**缺失 `HashMap` / `BTreeMap`、`HashSet` / `BTreeSet`、`VecDeque`、切片／借用迭代器（`iter` / `iter_mut`）**。
2. **`std/mem_impl/`**：仅有 `SystemAllocator`、`DefaultAllocator`、`RawBlock`、`Box`、`Layout`；**缺失 `ArenaAllocator` / 区域分配器、固定缓冲区分配器、智能指针／共享引用计数（如适用资源模型）**。
3. **`std/io_impl/` 与 `std/fs_impl/`**：
   - `reader/` 目录为空（仅 README）；目前只有单字节 `read_byte`（`!IoErr ?u8`），**缺失 `Reader` trait、缓冲读写（`BufReader` / `BufWriter`）、批量字节切片读取（`read` / `read_exact`）、按行／按字符串读取**。
   - `Writer` 仅有 stdout/stderr 非拥有句柄，`File` 仅支持路径 `comptime str` 打开／创建／删文件，**缺失运行时路径打开、目录遍历（`read_dir`）、文件元数据（`stat`）、seek、标准输入 `stdin` 包装**。
4. **`std/fmt_impl/`**：
   - 支持 `{}`、`{{`、`}}` 及 `bool`/整数/`char`/`str`/`String` 的 `Display`；**缺失浮点数格式化、格式化选项（`{:x}`/`{:.2}`/`{:>8}` 等）、`Debug` 输出**。
5. **`std/platform/`**：
   - 仅实现 `x86_64` Linux 原始系统调用（`read`/`write`/`open`/`close`/`unlink` 等）；**缺失其他 Unix（macOS/BSD）、Windows 及非 `x86_64` 架构支持**。

---

## 六、`verification` 包欠缺内容

- 当前状态：`library/verification/lib.fl` 仅 2 行注释和空 `pub mod prelude {}`。
- 按 `AGENTS.md` 与 `library/verification/README.md`：高级程序验证库（如逻辑 `Set`、`Map`、序列／不变式／ghost 规格库）当前按作者决策**暂缓**，仅保留包身份与空 prelude；但需注意不能阻断 `builtin/mem` 中 safe mode 所需基础内存规格的独立推进。

---

## 七、规范一致性与交叉检查结论

对 `library/` 全部 `.fl` 文件的专项扫描结果：
1. **`.symbol'builtin` 集中绑定规范**：符合规范。仅 `builtin/bindings.fl`、`builtin/primitives.fl`、`meta/lib.fl`、`meta/bindings.fl`、`meta/text_impl/bindings.fl`、`meta/numeric/bindings.fl`、`meta/types/bindings.fl`、`build/bindings.fl` 中存在 `'builtin` 访问，业务模块均通过具名绑定复用。
2. **`Option`/`Result` 枚举残留**：`library/` 源码中已清理为原生 `?T` 与 `!E T` 的 `OptionalOps`/`ErrorResultOps` trait，无枚举替身（注：`library/README.md:4-10` 提到的文件名仍写作 `builtin/option.fl`、`result.fl`，实际文件位于 `library/builtin/types/option.fl`、`result.fl`）。
3. **`comptime` 指针残留**：在 `library/meta/`、`library/attrs/`、`library/build/` 中未检出 `*self`、`.ref`、`.*` 写法。
4. **allocator 与错误命名规范**：`std` 已迁移的容器（`Box`/`Vec`/`String`）与错误类型（`AllocErr`/`ReallocErr`/`IoErr`/`Utf8Err`/`FormatErr`）均符合当前规范。

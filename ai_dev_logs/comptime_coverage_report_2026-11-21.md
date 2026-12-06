# Comptime 计算覆盖范围盘点报告（2026-11-21）

> 调研者：hydrogen（仅分析；依据 `compiler/comptime_compiler/src/lib.rs`、`compiler/comptime_interpretor/src/`、`compiler/comptime_runtime/src/`、`compiler/comptime_executor/src/`、`compiler/elaboration/src/program/required.rs` 与 `library/meta/` 实代码核对）

## 1. 执行引擎架构概览

当前 comptime 计算由四层协同完成：
- **`comptime_compiler`**：将 NIR 表达式编译为线性字节码指令（支持寄存器槽、预准备类型槽与预算控制）；不支持的节点在编译期显式返回 `Error::Unsupported` 或交由树解释器处理。
- **`comptime_interpretor`**：同时承载 `comptime_only`（编译期求值）与 reference `interpret`（非 comptime 参考执行），包含字节码执行器（`bytecode.rs`）与树解释器（`lib.rs::eval`）。
- **`comptime_runtime`**：提供宿主机无关的任意精度 `Integer`、定宽 `BitVec`、`f16`/`bf16`/十进制浮点、`Object` 与机器目标宽度转换。
- **`comptime_executor`**：提供纯 comptime 函数的查询身份、依赖追踪与记忆化缓存框架（`luna/src/memoization.rs`）。

---

## 2. 已覆盖的 Comptime 计算能力

### 2.1 标量、数值与位向量
- **整数**：任意精度 `Integer`（`+ - * / %`、一元取负、`div_trunc`/`rem_trunc`、与目标 `usize`/`isize` 的精确范围转换 `ComptimeIntegerConvert` / `TryIntegerConvert` / `IntegerRepresentation`）；全宽度有符号/无符号机器整数（`u8`..`u128`、`i8`..`i128`、`usize`/`isize`）。
- **浮点与数学 intrinsic**：`f16`、`bf16`、`f32`、`f64` 的精确十进制字面量、IEEE 算术、比较与 `comptime-intrinsic.*`（`fma`、`sqrt`、`sin`、`cos`、`exp`、`log`、`pow`、`floor`、`ceil`、`round`、`bitreverse`、`ctpop`、`ctlz`、`cttz`、`bswap` 等 40+ 标量操作，通过 `meta.math` 暴露）。
- **位向量（`BitVec`）**：`BitVecType`、`BitSlice`、`BitIndex`、`BitWindow`、`BitConcat`、`BitEqual`、`BitConvert`、`TakeBits`、`BitAssign`/`BitUpdate`。

### 2.2 控制流、函数与闭包
- **结构化控制流**：`Block`、`Let` / `var` / `Assign`、`If`/`Else`、`Loop`/`While`（`Break`/`Continue`）、`Return`、`Match` 模式匹配（含 `ComptimeListPatternView` 列表模式解构）。
- **函数与方法**：普通 `comptime fn`、`pure comptime fn`、泛型实例化（`FunctionInstance` / `PlannedFunctionInstance`）、trait 静态/动态方法分派（`TraitMethod`）、关联值（`AssociatedValue`）。
- **值引用接收者**：`meta.List`、`StructBuilder`、`EnumBuilder` 等已全面采用值引用 `self` 原地修改（支持嵌套结构字段与跨方法转发），不依赖指针语法。
- **局部闭包**：支持 `K::Closure` 在单次 comptime 调用生命周期内构造与调用（如 `list.map` / `try_map` / `fold` / `try_fold`）。

### 2.3 复合数据、原生错误/可选与编译期集合
- **原生可选与错误结果**：`?T`（`OptionalPresent`/`OptionalAbsent`）与 `!E T`（`ErrorConvert` 及错误匹配/早退），支持 `ComptimeOptionalOps` 与 `ComptimeErrorResultOps`。
- **复合数据结构**：`Tuple`、`Record` / 匿名记录、`struct`、`enum`（unit/tuple/named/定宽/符号 enum）、`newtype`（及 `NewtypeConvert`）。
- **编译器内置集合与文本**：
  - `meta.List<T>`（长度、索引、拼接、追加、`ComptimeEq`/`ComptimeHash`/`ComptimeOrd`）。
  - `meta.Object`（有序键值对构造、按名/按索引查询、拼接、追加、替换、切片、移除）。
  - `meta.Map<K, V>` 与 `meta.Set<T>`（已由 `8233f660` 合入，支持 `Type` 键与值引用语义）。
  - `str` 与 `Symbol`（字节长度、单字节读取、切片、拼接、`SymbolName`、`EnumName`）。

### 2.4 类型计算、反射与受检定义构造
- **类型即值（`Type`）**：`TypeValue`、`NominalType`、`NormalFormType` / `ApplyNormalForm`、`FunctionType` / `FunctionResultType`、`OptionalType`、`PointerType`、`ClosureType`、`TypeEqual`、`TypeKind`。
- **渐进 Type 与依赖参数**：支持前序／后序依赖 `Type` 实参的函数签名求值与 `defer` 变参类型构造（如 `std.fmt.Parse(format)` 编译期解析格式串生成变参类型列表）。
- **反射查询**：`NewtypeRepresentation`、`StructFieldTypes`、`StructFieldNames`、`EnumStructure`（groups/variants/shapes/fields/bit masks）、`DefinitionAttributes`（`attrs_of`）、`TypeLayout`。
- **受检定义构造**：`BuildStruct`（`StructBuilder`）、`BuildEnum`（`EnumBuilder`）、`BuildNewtype`（`NewtypeBuilder`），通过 `AllocatedDefinitionPublisher` 经类型求解器验证后发布回包世界。

### 2.5 Elaboration 期接入点
- `required.rs`、`extended.rs`、`input_selection.rs`、`open_functions/`、`dependent_inputs/`、`projections.rs`、`dynamic_instances.rs` 已将 comptime 计算接入：`const` 常量求值、`comptime { ... }` 块、`inline if` / `inline match` / `inline while` / `inline for`、`^attr` 属性求值、依赖子句输入与默认实参、`build.mode` / `build.target` / `build.package_metadata` 上下文查询。

---

## 3. 尚未覆盖 / 明确拒绝 / 受限边界

| 类别 | 当前状态与位置 | 说明 |
| --- | --- | --- |
| **代数效应（`Effect*`）** | `comptime_only` 下**不支持**（`effects.rs:126-128` 返回 `ErrorKind::Unsupported`；`comptime_compiler/src/lib.rs:3274-3278` 拒绝） | `EffectHandle`/`EffectRequest`/`EffectResume`/`EffectRun` 仅在非 comptime 的 reference `interpret` 路径运行。 |
| **Comptime 指针与常量地址** | **语言层面禁止**（`comptime_compiler/src/lib.rs:3268-3273, 3280` 返回 `Unsupported`；`ConstAddress` 在 `comptime_only` 返回 `PhaseMismatch`） | `AddressOf`/`ReadPointer`/`WritePointer`/`PointerField`/`BitWritePointer` 仅用于 reference 执行或 runtime，comptime 一律使用值与值引用。 |
| **跨阶段值与宿主平台原语** | **拒绝**（`K::StagedValue` 返回 `PhaseMismatch`；`std.os.linux` 等仅限 LLVM host） | 无法在 comptime 中执行目标平台系统调用、文件/网络 I/O 或裸内存分配。 |
| **字节码编译器未覆盖节点** | `comptime_compiler/src/lib.rs:3265-3281` 返回 `Error::Unsupported` | `And`/`Or` 短路、带参 normal-form 调用准备、`TemplateEqual` 走树解释器或受限；部分表达式仍依赖树解释器回退。 |
| **闭包跨边界导出/冻结** | `into_normal_term` 返回 `ErrorKind::Unsupported`（`lib.rs:6181-6193`） | 闭包只能在同一 comptime 调用内作为局部值调用，不能作为数据结果冻结或跨越普通 normal term 边界导出。 |
| **高级定义 Builder 与 CMTT 库接口** | **未实现**（见 `library/meta/`） | 缺少 `FnBuilder`/`TraitBuilder`/`ImplBuilder`/`TypealiasBuilder`，以及 `meta.code`（CMTT 组装）、`meta.ast`、`meta.macros`、`meta.compilation`、`meta.diagnostics`、`meta.runtime`（宿主任务桥接）。 |
| **双环境 / 外部存储边界** | 局部受限（见 `issues/0001`） | 涉及多环境/外部存储读取及带环境传递的泛型高阶闭包边界仍在持续收敛中。 |

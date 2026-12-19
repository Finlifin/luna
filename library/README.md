# Flurry 内置包 Sysroot（`library/`）

本目录包含 Flurry 语言全部 **6 个内置 sysroot 包**以及编译器语言项映射表 [`language-items.conf`](language-items.conf)。各内置包按最终 Flurry 设计范式编写，与 `luna` 编译器主线同步演进。

完整目录划分与模块归属约定见 [六包源码组织](STRUCTURE.md)。

---

## 六个内置包总览

除 `std` 外，其余五个内置包的 `prelude` 均默认导入（遵循普通通配解析与声明身份去重，不向提供者自身注入自己的 prelude）；`std.prelude` 需显式 `use std.prelude.*;` 导入。

| 包 | 默认 Prelude | 职责与核心内容 | 详细文档 |
|---|---|---|---|
| **`builtin`** | 是 | 基础原始类型（`bool`、`char`、`u8`–`u128`/`i8`–`i128`/`usize`/`isize`、`f16`/`bf16`/`f32`/`f64`、`str`、`BitVec<N>`、`Array<T, N>`、`Slice<T>`、`Tuple<...Es>`）、原生 `?T` / `!E T` 辅助协议（`OptionalOps`、`ErrorResultOps`）、资源协议（`Once`/`Clone`/`Copy`/`Drop`）、运算符/比较/转换/哈希/模式视图协议、内联效应迭代器（`Iterator`/`emit_item`）、`builtin.fmt`（`Display`/`Debug`/`ByteWriter`）、`builtin.text` 与运行时数学库 `builtin.math`（LLVM intrinsic 泛型包装） | [`builtin/README.md`](builtin/README.md) |
| **`meta`** | 是 | 编译期数据结构与计算：`meta.List<T>`、`meta.Object`、任意精度 `Integer`/`Float` 辅助、`meta.math`（编译期数学）、结构/枚举反射与动态类型构造器（`StructBuilder`、`EnumBuilder`、`BuildSymbol`/`BuildBits`）、同类同名编译期协议（`ComptimeEq`、`ComptimeHash`、`ComptimeDisplay`、`ComptimeListPatternView`、`ComptimeTextBytes`）、CMTT 代码构造与宏辅助接口 | [`meta/README.md`](meta/README.md) |
| **`attrs`** | 是 | 官方 `__flurry_*` 属性键的公开包装入口：`abi`、`comptime_phase`、`metadata`、`stable_since`、`attrs.packed.{byte,bit}`、`attrs.layout.align`、`attrs.mem.volatile`、`attrs.purity.{p0..p5}`、`attrs.effects.{direct_passing,stack_strategy}`、`attrs.macros.*`、`attrs.compilation.{intrinsic_enum,pipeline}`、`attrs.derivation.default`、`attrs.quote_fn_template.*` | [`attrs/README.md`](attrs/README.md) |
| **`build`** | 是 | 按声明归属包解析的编译期构建上下文：`build.mode`、`build.target`（`arch`/`os`/`pointer_bits`/`features`）及直接依赖的 `build.package_metadata(alias)` | [`build/README.md`](build/README.md) |
| **`std`** | **否（显式）** | 宿主运行时标准库（当前原生实现面向 x86_64 Linux）：运行时依赖分配器（`Allocator`、`SystemAllocator`、`DefaultAllocator`、`FixedBufferAllocator`、`ArenaAllocator`）、`Box`/`Vec`/`VecDeque`/`HashMap`/`HashSet`、`String`、`std.fmt`（编译期校验变参 `format`/`println`）、`std.io`、`std.fs`、`std.time`、`std.process`、`std.sync`、`std.net`、`std.runtime`、`std.os.{linux,unix}` | [`std/README.md`](std/README.md) |
| **`verification`** | 是 | 内存规格、视图格代数与回调契约原语（`MemoryView`、`MemoryEffect`、`AsCell`、`read`/`write`/`kill`/`move`/`connect`/`system`、`modify`/`empty_effect`/`empty_view`/`union_view`、`sub_view`/`separated`、`reach_subset`/`reach_static`、`repeatable`/`nonescaping_args`、`ptr_from_addr`/`spec_ptr_cast`）；位于无环 sysroot DAG 第二层（`attrs <- verification <- builtin <- meta <- build <- std`），高级形式化 OSL 证明库后续在此扩展 | [`verification/README.md`](verification/README.md) |

---

## 核心设计契约

1. **没有 `Option` / `Result` 枚举**：可选值使用语言原生 `?T`（`null`、`x?`）与 `OptionalOps<T>`，错误结果使用独立 ABI 的原生 `!E T` / `![...] T`（`error e`、`x!`、`catch`）与 `ErrorResultOps<T, E>`，不引入包装枚举。
2. **错误类型命名规范**：错误类型采用 `PascalCase` 并以 `Err` 结尾（如 `IoErr`、`AllocErr`、`ReallocErr`、`Utf8Err`、`NetErr`），错误枚举变体采用 `PascalCase`；普通枚举变体保持 `snake_case`。
3. **运行时依赖分配器范式**：`Box`、`Vec`、`VecDeque`、`HashMap`、`HashSet`、`String` 与 `std.fmt.format` 等均通过可选类型参数与运行时依赖参数接收分配器（`where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default`），默认全局分配器零存储开销，自定义分配器按身份静态区分并在方法与 `Drop` 间安全传递。
4. **Trait 两相与编译期值引用**：
   - 仅用户不会直接调用方法的协议 trait（如模式视图、变参收集器）优先采用单 trait 两相（`^attrs.comptime_phase` + `comptime impl`）。
   - 同时存在 runtime 与 comptime 同名方法且由用户直接调用的协议（如 `Eq`/`ComptimeEq`、`Hash`/`ComptimeHash`、`Display`/`ComptimeDisplay`）分别提供普通 trait 与 `pure comptime trait`，不加 `comptime_` 方法名前缀。
   - `comptime` 阶段不存在源码指针，所有编译期接收者方法（如 `meta.List`、`meta.Object`、`StructBuilder`、`EnumBuilder`）使用值引用 `self` 语义。
5. **集中绑定层与语言项映射**：原始编译器符号（`.symbol'builtin`）只允许出现在各内置包的集中绑定文件（如 `builtin/primitives.fl`、`builtin/bindings.fl`、`meta/bindings.fl`）中，其余库代码和用户代码统一经公开具名绑定使用；[`language-items.conf`](language-items.conf) 使用真实声明路径绑定语言协议与 LLVM scalar math intrinsics。
6. **通用化类型与内置类型豁免**：`Tuple` 通过通用绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供，保留 normal-form 头；六个内置包允许为编译器内置类型编写固有与 trait `impl`（不触发孤儿规则限制），`math` 归属 `builtin.math` / `meta.math`，不另立第七个内置包。

---

## 使用与验证

### 直接配合 `luna` 使用完整 sysroot

```sh
# 类型检查任意依赖内置包与 std 的源码
./target/release/luna check development/examples/host-println.fl --sysroot library

# 构建并运行原生 Linux 演示（编译期校验格式串 + 异构变参 + std.io/std.os.unix）
./target/release/luna build development/examples/host-println.fl --sysroot library --output /tmp/flurry-println
/tmp/flurry-println

# 或直接通过演示脚本运行
python3 -B development/demo_println.py
```

### 运行库级与宿主集成测试套件

```sh
# 完整库级检查套件（支持 --stage 选择单个或多个阶段，如 native-tuple、native-math、
# attributes、merged-attributes、inline-iteration、sysroot-meta、sysroot-builders、
# sysroot-build-mode、sysroot-build-target 等）
python3 -B development/library_check.py --release --timeout 900

# 精选跨包与 O0/O3 优化一致性宿主示例
python3 -B development/host_examples.py library-iteration library-result library-option-callback \
  custom-order library-conversion --release-driver --compare-optimization --timeout 900

# std 容器、分配器与格式化端到端原生测试
python3 -B development/check.py --timeout 900 -- test --release -p luna \
  --test std_allocators_collections_io --test collections_and_string --test library_std_format
```

`builtin/math_intrinsics.fl` 与 `language-items.conf` 已为 38 个标量浮点/整数 LLVM intrinsic 提供默认绑定（支持 `f16`/`bf16`/`f32`/`f64` 分类、舍入、`sqrt`/`fma`/`ldexp` 及固定宽度整数饱和/极值/位操作），无需手工重复传递全部 `--host-intrinsic` 标志。

---

## 当前边界与待完善项

- **平台覆盖**：`std` 原生系统调用与底层 runtime 当前主要面向 `x86_64` Linux；macOS/Windows 宿主封装与 OS 线程/socket/futex 系统调用后端尚待接入。
- **尚未接通的编译器能力依赖**：`String.as_str()` 借用视图（依赖 `&r T` 可达性限定类型与 backing-region 证明，见 [`development/repros/native-text-method-provenance.fl`](../development/repros/native-text-method-provenance.fl)）、`async` 效应处理器与 `.use(pool)` 降码、符号位宽 `BitVec<N>` 与 `Array<T, Self.N>`、任意宽度整数 `u5`/`u6`、`meta.runtime` 宿主调用，以及暂缓的 `verification` 高级证明库。
- **第三方与 Tier-2 生态协议**：序列化、正则、HTTP、数据库、加密、张量等薄协议包不属于六个内置包，统一维护在 [`ecosystem/`](../ecosystem/README.md)。

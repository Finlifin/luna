# Issue 0009: `std.ffi.c`（`StaticLink` / `DynamicLink` / `c.Ptr` / `c.ConstPtr`）编译器能力缺口汇总

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-11
- **基线提交**：`34bf5b0a`（`dev`）
- **背景**：按作者确认的 FFI 方案实现了 `library/std/ffi/c.fl`（`c.void`、`c.Ptr<T>`、`c.ConstPtr<T>`、`EffectiveReturnType` 默认将 `Ptr`/`ConstPtr` 返回值套 `?`、`CallConv`、`FunctionDescriptor`/`c.func`、`GlobalDescriptor`/`c.global`、`DynamicLib` 真 POSIX `dlopen`/`dlsym`/`dlclose` + 弱符号 `weak_symbol`、`StaticLink`、`DynamicLink`）以及 `meta.Map<Symbol, V>` 的 `ExtendedVariadicCollector`。其中 `c.Ptr`/`c.ConstPtr`、`EffectiveReturnType` 和 `DynamicLib.open("libm.so.6")` 调用真实 C `sin(0.5)` 与缺失弱符号返回 `null` 均已端到端跑通；完整 `c.StaticLink { ... }` / `c.DynamicLink { ... }` 编译期生成仍依赖以下 4 项编译器能力。

---

## 1. [P0] 双变参路由（位置变参 + 扩展属性变参）与 `ExtendedVariadicCollector` VM 接通

- **现象**：
  - `StaticLink(...paths: meta.List<str>, ...symbols: meta.Map<Symbol, Any>)` 与 `DynamicLink(..._ignore: Tuple<>, ...symbols: meta.Map<Symbol, Any>)` 同时包含位置变参（`VariadicCollector`）与扩展命名属性变参（`ExtendedVariadicCollector`）。
  - 当前 `compiler/fcu_tyres/src/calls.rs:265-293` 仅路由单个 `VariadicCollector`（多个时返回 `AmbiguousVariadicTarget`），`compiler/fcu_elab/src/exprs.rs:11385` 也只取第一个变参槽位。
  - 调用 `const libm = c.DynamicLink { sin: fn(f64) -> f64, sqrt: fn(f64) -> f64 }.expect("bad desc");` 通过了语法解析与类型检查，但在 comptime VM 求值时因第二个变参 `symbols` 未被收集填充，报错：`read of uninitialized comptime local`。
- **修复方向**：
  - 在 `fcu_tyres` / `fcu_elab` 中支持「位置 `VariadicCollector`（含 `..._ignore: Tuple<>` 禁止位置参数）+ 具名 `ExtendedVariadicCollector`（`...symbols: meta.Map<Symbol, Any>`）」双变参路由，并将扩展调用 `{ k: v, ... }` 通过 `comptime_extended_variadic_collect` 填充为 `meta.Map<Symbol, Any>`。

---

## 2. [P0] `StaticLink` / `DynamicLink` 的编译期方法合成与链接指令发射

- **现象**：
  - `meta.StructBuilder` 目前可生成字段结构（如 `DynamicCLibrary` 的 `.__handle: DynamicLib` 与各弱符号 `?FnTy` 字段），但尚不支持：
    1. 为编译期生成的 `Type` 附加 `impl` 方法（如 `DynamicLink` 的 `pub fn instantiate(path: str) -> !LinkErr Self` 及自动将 C `Ptr<T>`/`ConstPtr<T>` 返回值做 null 检查包装为 `?Ptr<T>`/`?ConstPtr<T>` 的调用包装器）；
    2. 在 `StaticLink` 求值并被引用时向链接器发射 `-l<lib>` 与外部符号声明（以及处理 `.weak = true` 的弱链接符号属性 `ExternalWeakLinkage`）。

---

## 3. [P1] C-ABI 函数指针类型与 C 可变参数（`.variadic = true`）

- **现象**：
  - 目前通过 `dlsym` 获取的符号地址在 x86-64 SysV 上强转为 `fn(f64) -> f64` 可正常调用 `libm` 的 `sin(0.5)`，但通用跨平台 FFI 需要显式带调用约定的函数指针类型（如 `^attrs.abi(.c) unsafe fn(...) -> ...`）以支持结构体按值传递、Windows ABI 及调用点自动要求 `unsafe`。
  - LLVM `isVarArg = true`（C `...` / `printf`）尚未在 `fcu_iir` / `llvm_capi_builder.rs` 接通。

---

## 4. [P1] `^attrs.abi(.c)` 支持 `struct` 布局与 `^attrs.abi.c` / `^attrs.abi.export` 属性统一

- **现象**：
  - `compiler/fcu_elab/src/sigs.rs:4646` 当前限制 `__flurry_abi` 仅可用于 runtime 函数声明，不支持 `^attrs.abi(.c) struct Node`（需放行 `struct` 并将布局设为 C `repr(C)`）。
  - `KNOWN_RESERVED_ATTR_KEYS` 尚未登记 `__flurry_export`（当前仅 `parse_item_attrs` 通过源码子串匹配 `export_c`/`no_mangle`）。
  - 另注：仓库内已有大量 `std.sys.*` 使用 `^attrs.abi(.c)` 函数构造语法，如需切换为 `^attrs.abi.c` / `^attrs.abi.export` 模块常量语法，需同步迁移 `library/attrs/` 与 `library/std/sys/`。

---

## 5. 附：`some_variant` 调查结果

- 全仓检索 `docs/`、`library/`、`compiler/` 均无 `some_variant` 标识符。
- Flurry 原生可选类型 `?T` 在 `builtin.types.optional_ops` 中提供 `is_some`/`is_none`/`expect` 等操作（无需额外枚举包装）；`c.Ptr<T>` / `c.ConstPtr<T>` 作为非空指针包装，套 `?` 后（`?c.Ptr<T>` / `?c.ConstPtr<T>`）可直接复用原生 `?T` 与空指针 niche 优化（待后端对单 `usize` 非零包装结构启用 niche 压缩）。

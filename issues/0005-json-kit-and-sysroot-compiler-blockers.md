# Issue 0005: `json_kit` 重构与 sysroot 完善暴露的编译器缺陷汇总

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-09（2026-12-10 在纯 FCU `872f0b3b` 基线复核并修复）
- **基线提交**：`6a48cb33` → `872f0b3b` → `f9b1bb38`（`dev`）
- **背景**：在重构 `packages/json_kit` 与完善 `builtin`/`std` 接口时，暴露出一组与语言正式设计不符的编译器缺陷。

### 纯 FCU（`f9b1bb38`）修复状态摘要

| # | 简述 | 状态 | 备注 |
|---:|---|---|---|
| 1 | `inline if T is do` 类型收窄 | **已修复** | `ccdd7e7b` 补齐 `NodeKind::TypeBindPattern` lowering、泛型类型模式匹配（含 `'ArenaAllocator<>`、`'Box<U>`、具名模式与默认子句参数）并修复 `luna fmt` 栈溢出；已在 `json_kit` `alloc_kind_of` 落地 |
| 2 | `unsafe { p.as(*OtherType) }` | **已修复** | 已在 `json_kit` 全面替换普通 `cast_ptr`；同步修复 `fcu_verify` `UnaryConv`/`DynCast` 丢 provenance 导致 ThinLTO 误标 `memory(none)`（`5a0a233b`） |
| 3 | 运行时函数 `comptime T: Type` 参数 | **已修复** | `bf52f2ac` 在 IIR 降码折叠 `Type == Type` / `Type != Type`、将转发的 `comptime T: Type` 接入 `Type.size_of` 等内建、并按默认子句参数求值表达式位名义类型应用（如 `ArenaAllocator<>`） |
| 4 | `let x? = opt else { fail() };` | **已修复** | `bfecb523` 在 `fcu_verify` 依据 `TermId::NEVER` 标记发散状态，不再把 `NoReturn` 分支并入视图借用状态；已移除 `conformance_tests.fl` 全部 38 处冗余 `return` |
| 5 | 拒绝非规范 `inline expr match` | **已修复** | `8df23d62` 在 `ast_lowering` 拒绝 `inline expr match { ... }` 并提示使用 `inline if expr is do { ... }` |
| 12 | `&view !Err T` 视图污染错误分支 | **已修复** | `bfecb523` 在 `fcu_verify` 将错误联合结果按成功/错误分支拆分视图依赖，错误传播不再被成功分支 `&view` 污染，同时保留成功分支逃逸检查 |
| 13 | 写入 `*T` 字段（`self.cur.* = ...`） | **已修复** | `bfecb523` 修复 `is_closed_concrete_term` 与 `CallIndirect` 诊断守卫；`f9b1bb38` 在 `-O0`/`-O3` 下端到端覆盖 `self.cur.* = p`、`write_ptr`/`read_ptr`（对齐与非对齐）、泛型/嵌套游标、`*?*u8` 出参、可选指针字段、`Vec.as_ptr` 与 `RawBlock.ptr` |
| 14 | `comptime` 上下文应拒绝 `inline` 控制流 | **已修复** | `8df23d62` 在 `comptime` 上下文以 `[E2231]` 拒绝 `inline if`/`inline when`/`inline for`，同时支持普通 `if`/`when`/`for` 的编译期类型分支折叠与元组展开，并清理 `library/` 与 `json_kit` 既有误用 |

---

## 1. `inline if T is do` 在未实例化泛型运行时函数中无法解析 type contract 且未做类型收窄

### 现象
在普通泛型运行时函数中使用官方类型模式匹配语法 `inline if T is do { 'u64 => ... }`：
1. 未实例化体检查阶段直接报错：
   `Error: required comptime evaluation failed: type contract could not be resolved during comptime evaluation`
2. 即使在允许的上下文中（如 `derive fn` 或带单态化调用），分支内不会按 PTC / occurrence typing 将 `v: T` 与返回类型 `T` 收窄为 `'u64`，必须借助 `builtin.mem.ptr_cast<T, u64>` 和 `MaybeUninit<T>` 绕过。
3. 对比：等价的 `inline when { T == u64 => v, T == u32 => v.as(u64), else => 0 }` 在当前编译器下可以通过并正确完成类型收窄。

### 最小复现
```flurry
fn to_u64(v: T) -> u64 where T: Type {
    inline if T is do {
        'u64 => v,
        'u32 => v.as(u64),
        _ => 0,
    }
}

pub fn main() -> i32 {
    let _ = to_u64<u64>(42);
    let _ = to_u64<u32>(7);
    0
}
```

### 预期行为
`inline if T is do { 'u64 => ... }` 应与 `inline when { T == u64 => ... }` 同样在实例化前保留残余检查，并在各模式分支内通过 PTC / occurrence typing 收窄 `T` 及相关绑定与返回类型。

---

## 2. 指针类型转换 `p.as(*OtherType)` 未支持

### 现象
对安全/原始指针执行 `unsafe { p.as(*u64) }` 报错：
```text
Error: cannot convert `*u8` to `*u64` via `.as(*u64)`
  unsupported conversion from `*u8` to `*u64`
```
导致所有指针重解释被迫改写为 `builtin.mem.ptr_cast<u8, u64>(p)`。

### 最小复现
```flurry
fn test_ptr_as(p: *u8) -> *u64 {
    unsafe { p.as(*u64) }
}
pub fn main() -> i32 { 0 }
```

### 预期行为
在 `unsafe` 上下文中支持 `p.as(*OtherType)`（并明确高对齐转换的对齐前置条件/检查策略）。

---

## 3. 运行时函数的 `comptime T: Type` 值参数无法使用

### 现象
当运行时函数直接将 `comptime T: Type` 放在普通形参列表中（而非 `where T: Type` 子句中）：
- 普通运行时函数报：
  `luna: error: resource verification failed: staged runtime function requires a specialized direct call`
- 泛型/复杂调用场景下报：
  `staged argument cannot be frozen: Type`

### 最小复现
```flurry
fn test_comptime_type_param(comptime T: Type) -> usize {
    Type.size_of(T)
}
pub fn main() -> i32 {
    let _ = test_comptime_type_param(u64);
    0
}
```

### 预期行为
`comptime T: Type` 应可作为运行时函数的 staged 编译期形参，在直接调用点特化并通过资源验证。

---

## 4. `let x? = opt else { fail() };`（发散 `NoReturn` 表达式）被静态流分析 `[E7012]` 拒绝

### 现象
当 `fail() -> NoReturn` 且 `let-else` 的 `else` 块中仅写 `fail()`（不加 `return`）时，静态流分析报：
```text
[E7012] Error: invalid function signature for static flow verification
  function declaration signature could not be validated for flow analysis
```
改成 `else { return fail(); };` 即可通过。

### 最小复现
```flurry
fn fail() -> NoReturn {
    builtin.control.runtime_abort()
}
fn demo(opt: ?u64) -> u64 {
    let v? = opt else { fail() };
    v
}
pub fn main() -> i32 { 0 }
```

### 预期行为
`else` 块类型为 `NoReturn` 即已满足发散要求，无需强制添加 `return`。

---

## 5. 前端未拒绝非规范的 `inline expr match { ... }` 语法

### 现象
Flurry 正式语法仅定义 `inline if expr is do { ... }`，并未设计 `inline expr match { ... }`，但当前前端 parser 允许 `inline T match { ... }` 通过解析并进入后续阶段。

### 预期行为
前端应拒绝 `inline expr match`，并在诊断中提示使用 `inline if expr is do { ... }`。

---

## 6. `derive fn` 内的局部 `fn` 定义与闭包内 `inline for` 反射受限

### 现象
1. 在 `derive fn` 内部定义局部 `fn` 会在派生实例化时报错：
   `local definition cloning requires a template lexical scope`
2. 在 `derive fn` 内部将 `inline for field in meta.reflection.struct_field_names(Self)` 放入闭包时，闭包内 `FieldType` 的 trait 约束解析失败。

### 预期行为
`derive fn` 模板克隆应保留局部函数词法域，且闭包内可正常继承外层 `derive fn` 的 `inline for` 类型反射与 trait 约束。

---

## 7. `builtin` 数值类型族 trait（如 `SignedInt` / `UnsignedInt` / `Integer`）的泛型数值边界需求

### 需求说明
目前 `builtin.numeric` 尚未提供统一的整数族 trait（含 `MIN`、`MAX`、`BITS` 及与 `u64`/`i64` 的安全窄化转换），导致 `json_kit` 等库在解析/格式化整型时不得不按类型名穷举 `u8..u64, usize, i8..i64, isize`。补齐该数值 trait 族时若需编译器内建关联常量或泛型转换支持，需上游配合打通。

---

## 8. 泛型 `HandleError` handler 调用反射函数 & 闭包 handler 在大型 `derive fn` 中触发静态流预算耗尽

### 现象
1. 将 `deriving.fl` 中重复的错误清理抽为 `StructFieldsMaskDroper<T>` 并实现 `HandleError<DeserializeErr, !DeserializeErr R>` 时，在 `handle_error` 内调用含 `meta.reflection.struct_field_names(T)` 的 `drop_struct_fields_mask<T>` 报错：
   `Error: required comptime evaluation failed: type mismatch during comptime evaluation`
   （`impl HandleError` 检查阶段用未特化的抽象 `T` 急切求值了被调函数中的 `meta.reflection.struct_field_names(T)`）。
2. 改用非泛型 `StructFieldsMaskDroper<c>` 包装无捕获闭包 `|a: usize, m: u64| drop_struct_fields_mask<Self>(a, m)` 并通过 `.use(droper)!` 应用后，前端与 elaboration 均通过，但在 `derive fn from_json` 的 `inline for` 循环中触发静态流验证预算耗尽：
   `[E7010] Error: static flow verification failed: (verification-unknown (resource budget-exhausted))`
3. 同时，`T == u8 or T == u16 or T == u32 => v.as(u32)` 析取条件目前不会触发 PTC/occurrence typing 窄化（单等式 `T == u8 => v.as(u32)` 可以正常窄化）。

### 预期行为
- 泛型 `impl HandleError` 中调用依赖 `T` 的编译期反射函数应延迟至具体实例化求值；
- 在 `derive fn` 中多点复用同一 `.use(droper)!` 不应导致静态流验证预算呈指数级膨胀；
- `inline when` 中形如 `T == u8 or T == u16 or T == u32` 的类型析取条件应支持分支内公共操作（如 `.as(u32)`）的类型检查与窄化。

---

## 9. `impl *T` 中带 `comptime` 参数的方法在具体调用点丢失返回类型 `T` 替换

### 现象
在 `impl *T where T: Type` 中定义 `pub unsafe fn read_ptr(self, comptime .aligned: bool = true) -> T`，当在 `*u8` 上调用 `bp.read_ptr()` 时，方法体内 `target.Memory.ptr_read'intrinsic(self).as(T)` 已解析为 `u8`，但返回类型仍保留刚性 `T`，报错：
`[E6001] Error: type mismatch: expected T, found u8`。
而在方法自身声明 `where U: Type` 的 `read_padding<U>(self, offset, comptime .aligned: bool = true) -> U` 则正常通过。

---

## 10. `let k: ?T = expr!;` 同时组合错误传播与可选提升时触发 `TemporaryEnd` 冲突

### 现象
在 `JsonRawReader.object_key_impl` 中写：
```flurry
let k: ?RawKeySpan = unsafe { self.read_key_colon_at(p, e) }!;
k
```
原生编译准备阶段报错：
`luna: error: cannot prepare resource-checked native compilation: cleanup site has no unique runtime boundary in object_key_impl (TemporaryEnd, 2 matches)`。
拆分为 `let k = unsafe { self.read_key_colon_at(p, e) }!; let out: ?RawKeySpan = k; out` 后即可正常通过。

---

## 11. 调用基础类型上带 `comptime Dst: Type` 的 `pure fn try_to` 会污染下游包的 P3 调用图认证

### 现象
在 `library/builtin/numeric/builtin_methods.fl` 中为 `impl u64` / `impl i64` 定义 `pub pure fn try_to(self, comptime Dst: Type) -> ?Dst`（内部通过 `inline when { Dst == usize => ... }` 分发），当 `packages/fast_num` 调用 `v.try_to(usize)` 时，下游包中毫不相干的默认参数表达式报错：
`Error: default expression requires P3 stability/termination evidence; call graph or operations could not be certified`
指向 `quote .allocator: lift *A = DefaultAllocator.default`。
改为非 staged 方法 `v.try_to_usize()` / `v.try_to_isize()` 后立即通过。

---

## 12. 带内存视图限定的错误联合返回类型 `&view !Err T` 会将 `view` 污染到错误分支

### 现象
当方法返回 `&Self.as(ByteWriter).spare_view(self) !Err ?*u8` 时，调用方在返回 `![SerializeErr, W.as(ByteWriter).Err] void` 的函数中通过 `!` 或 `match { error err => return error err }` 传播错误分支，触发：
`[E7304] Error: return value depends on input memory views not declared in return type: function encode_json returns a view depending on result of sink_ensure_spare (spare_view(...))`。
即使错误分支 `Err` 与最终返回值 `void` 均不包含任何视图，仍被成功分支的 `&view` 污染。拆分为 `reserve_spare(...) -> !Err bool` + `spare_ptr() -> &spare_view ?*u8` 后通过。

---

## 13. 原生资源检查准备阶段不支持通过指针写入 `*T` 字段（`self.cur.* = new_cur` / `write_ptr`）

### 现象
将结构体字段从 `usize` 地址迁移为原生指针（如 `JsonRawSink { cur: *u8, end: *u8, base: *u8 }`）后，前端类型检查与内存视图检查均全部通过，但在原生编译准备阶段报错：
1. 直接赋值 `self.cur.* = new_cur;`（或 `out.cur.* = p;`）：
   `luna: error: cannot prepare resource-checked native compilation: text descriptor pointer target is unknown (site=write_pointer, fn=set_cur, ty=(pointer (primitive u8)), text_n=0, code_n=0, places_n=1)`
2. 改为 `self.cur.write_ptr(new_cur);`：
   `luna: error: cannot prepare resource-checked native compilation: text descriptor pointer target is unknown (site=ptr_write_intrinsic, fn=write_ptr, ty=(pointer (primitive u8)), input0_ty=(pointer (pointer (primitive u8))))`

### 影响
凡是需要原地更新 `*T` 字段的可变游标/缓冲区结构（如 `JsonRawSink`、`JsonRawReader`、`DomCursors` 等在扩容或前进时写回 `self.cur.*` / `self.base.*`），以及通过 `*?*u8` 出参写回指针的辅助函数，目前均会被该原生准备阶段缺口阻塞，导致无法彻底消除 `usize` 地址与 `builtin.mem.raw_ptr`。仅构造后不可变的 `*u8` 字段（如 `JsonScanner { base: *u8, pos: usize, len: usize }`）可以通过。

---

## 14. `comptime` 上下文中应拒绝 `inline if` / `inline when` / `inline for`

### 现象
当前前端允许在 `pure comptime fn`（以及 `comptime { ... }` 等编译期上下文）中书写 `inline when` / `inline if` / `inline for`，例如：
```flurry
pure comptime fn schema_kind() -> !SchemaErr SchemaKind {
    inline when {
        Type.predicates.is_struct(Self) => SchemaKind.struct_kind,
        Type.predicates.is_enum(Self) => SchemaKind.enum_kind,
        else => return error SchemaErr.UnsupportedType,
    }
}
```

### 预期行为
`inline` 控制流是 **runtime 上下文的独有语义**，作为连接 comptime 与 runtime 两个宇宙的桥梁（在运行期函数中做编译期分支裁剪与循环展开）；在纯 `comptime` 上下文中普通 `if` / `when` / `for` 本身就在编译期求值，编译器应明确拒绝在 `comptime` 上下文中使用 `inline` 控制流。

---

## 15. `BitVec` 位模式匹配（`x'bitvec match { 0b... => ... }`）在 `fcu_iir` 降码为无条件命中且丢失段绑定

### 现象
在 `ce274a0c` 基线上对 `BitVec` 使用位向量模式匹配（`docs/control-flow/pattern-matching/bitvec.md`）：
1. 固定位 + 匿名段模式如 `b'bitvec match { 0b01(_: BitVec<1>) 00101 => true, _ => false }` 编译通过，但生成的机器码直接无条件返回 `true`（未发射掩码与固定位比较，连 `0u8` 也命中第一分支）。
2. 带命名绑定的位段模式如 `bits'bitvec match { 0b(_: BitVec<1>) 00000000000 (frac: BitVec<52>) => frac.as(u64), _ => 0 }` 在前端报 `[E2201] Error: unresolved identifier 'frac'`。
3. 对比：固定位宽 `pattern enum`（`.base_type u64, .width 64, .discrete_tag true`）的构造与变体匹配可正常工作。

### 最小复现
```flurry
pure fn is_exp_char(b: u8) -> bool {
    b'bitvec match {
        0b01(_: BitVec<1>) 00101 => true,
        _ => false,
    }
}
pub fn main() -> i32 {
    if is_exp_char(0u8) { 10 } else { 0 } -- 实际返回 10
}
```

### 预期行为
`BitVec` 值上的 `0b`/`0o`/`0x` 分段模式匹配应正确绑定 `(name: BitVec<N>)` 并在 IIR/LLVM 降码中生成精确的位掩码与固定位比较。

---

## 16. 文件/目录模块不支持通过模块 configuration 声明为 `pub`，迫使内置库全部使用 `xxx_impl/` + `lib.fl` 巨型重导出

- **涉及模块**：`resolve` (`compiler/resolve/src/scanner/vfs_scanner.rs`, `ast_scanner.rs`)
- **文档依据**：`docs/code-organization/modules-and-sources.md`（“自动建立的模块默认包内可见。文件中的 configuration 附着到该文件模块；目录 mod.fl 中的 configuration 附着到目录模块”）、`docs/code-organization/visibility.md`（`configuration -> .id expr`）

### 现象
1. `vfs_scanner.rs:223-230` 的 `reserve_module` 对所有自动发现的文件模块（`foo.fl`）和目录模块（`foo/`）一律硬编码 `vis: Visibility::Package`。
2. `ast_scanner.rs` 尚未消费文件/目录模块的 visibility configuration（如 `.visibility = .pub` 或等效配置）来提升模块本身对外可见性。
3. 因此若目录直接叫 `std/cmp/` 或文件叫 `std/cmp.fl`：
   - 外部包访问 `std.cmp.*` 会报 `[E4012] not accessible from this module`；
   - 在 `lib.fl` 写 `pub mod cmp { ... }` 会与同名文件/目录模块冲突（`DuplicateDefinition`）；
   - 在 `lib.fl` 写 `pub use cmp;` 同样重名且违反“再导出不能扩大原始声明可见性”。
4. 结果整个 `library/std`、`library/meta`、`library/builtin` 被迫全部命名成 `xxx_impl/`，并在 `lib.fl` 中手写上千行 `pub mod xxx { pub use xxx_impl.{...}; }`。

### 预期行为
支持在文件模块顶部或目录 `mod.fl` 中通过模块 configuration（或等价语法）将模块自身标记为 `pub`，使得 `library/std/cmp.fl`、`library/std/thread/mod.fl` 等可以直接成为公开模块，彻底消除 `xxx_impl/` 与 `lib.fl` 的冗余全量重导出。

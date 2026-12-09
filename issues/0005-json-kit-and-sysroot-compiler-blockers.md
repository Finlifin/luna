# Issue 0005: `json_kit` 重构与 sysroot 完善暴露的编译器缺陷汇总

- **日期**：2026-12-09
- **基线提交**：`6a48cb33`（`dev`）
- **背景**：在重构 `packages/json_kit` 与完善 `builtin`/`std` 接口时，暴露出一组与语言正式设计不符的编译器缺陷。按作者要求暂不修改 `compiler/`，将所有最小复现、实际报错与预期行为集中记录于此，供上游修复。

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

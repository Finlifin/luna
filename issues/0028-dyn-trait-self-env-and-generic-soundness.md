# Issue 0028 · `dyn Trait` 前端误收异构 `Self` 混用、非空 `quote` 环境擦除与泛型方法，并在 LLVM 发射阶段崩溃

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Dynamic Interface Soundness & Frontend/Backend Mismatch）。** 按[动态接口与环境](../docs/traits/dynamic-interfaces.md)，`dyn Trait` 必须静态拒绝三类非法操作并正确支持 `Self` 返回再封闭：
1. **不同隐藏 `Self` 参数混用（D28-A，安全隐患）**：将基于 `struct A` 构造的 `da: dyn Same` 传给基于 `struct B` 构造的 `db.same(da.ref)`（或按值 `db.same(da)`），前端未报拒绝错误，反而把 `other: *Self` 替换成了 `*dyn Same` 并接受了 `check`，随后在 LLVM 发射阶段崩溃。
2. **裸 `dyn Trait` 静默擦除非空 `quote` 环境（D28-B，安全隐患）**：将依赖运行时环境 `quote cal: lift *Cal` 的 `Sensor<c.ref>.ref.dyn(Reading)` 传给裸 `fn show(r: dyn Reading)`，前端未推导出 `%c dyn Reading` 也未拒绝向裸 `dyn Reading` 擦除环境，`check` 零报错通过，随后在 LLVM 发射阶段崩溃。
3. **含泛型子句方法在 `dyn Trait` 上调用（D28-C）**：在 `dyn Gen` 上调用 `fn id(*self, x: T) -> T where T`，前端未拒绝不可动态分派的泛型方法，随后在 LLVM 发射阶段崩溃。
4. **文档正例 `Self` 返回方法（D28-D）**：按[动态接口与环境](../docs/traits/dynamic-interfaces.md#self-结果与参数)定义的 `trait Dup { fn dup(*self) -> Self; fn code(*self) -> i32; }`，前端 `check` 通过，但在 LLVM 发射阶段同样报 `missing linked callee 0` 崩溃。

## 最小复现

### D28-A · 不同具体 `Self` 类型的 `dyn Same` 混用被前端误收

```flurry
trait Same {
    fn same(*self, other: *Self) -> i32;
}
struct A { x: i32 }
struct B { p: *i32, q: i64 }
impl Same for A {
    fn same(*self, other: *Self) -> i32 { self.x.* + other.x.* }
}
impl Same for B {
    fn same(*self, other: *Self) -> i32 { self.p.*.* + other.p.*.* }
}
fn main() -> i32 {
    let a = A { x: 1i32 };
    let v = 2i32;
    let b = B { p: v.ref, q: 3i64 };
    let da: dyn Same = a.ref.dyn(Same);
    let db: dyn Same = b.ref.dyn(Same);
    db.same(da.ref)
}
```

按[动态接口与环境](../docs/traits/dynamic-interfaces.md#self-结果与参数)（第 51 行）：“需要 Self 参数的方法要求输入确实属于同一隐藏具体类型及必要依赖关系。两个值都写成 dyn Trait，并不能证明它们的 Self 相同。没有可用证据时该次调用拒绝，不以接口名相同执行未经检查的转换。”实际 `luna check` 退出 **0**，而 `luna build --opt-level 0` 崩溃报错：
`CGU pkg6_mod0_s0 direct LLVM-C emission failed: (emit-error sink "missing linked callee 0 in ...")`（按值参数 `other: Self` + `db.same(da)` 现象完全相同）。

### D28-B · `Sensor<c.ref>.ref.dyn(Reading)` 静默擦除非空 `quote` 环境

```flurry
trait Reading { fn read(*self) -> i32; }
struct Cal { offset: i32 }
struct Sensor where quote cal: lift *Cal { value: i32 }
impl Reading for Sensor<cal> where quote cal: lift *Cal {
    fn read(*self) -> i32 { self.value.* + cal.offset.* }
}
fn show(r: dyn Reading) -> i32 { r.read() }
fn main() -> i32 {
    let c = Cal { offset: 8i32 };
    let s = Sensor<c.ref> { value: 10i32 };
    show(s.ref.dyn(Reading))
}
```

按[动态接口与环境](../docs/traits/dynamic-interfaces.md#表示与资源)（第 37–39 行）：“所选实现需要额外环境时，构造推导出 `%c dyn Trait`，环境为空才消去限定……赋给裸 dyn 目标不能悄悄丢弃非空 c。”实际 `luna check` 退出 **0**，`luna build` 报 `missing linked callee 0`。

### D28-C · `dyn Gen` 调用泛型成员 `fn id(*self, x: T) -> T where T`

```flurry
trait Gen { fn id(*self, x: T) -> T where T; }
struct S {}
impl Gen for S { fn id(*self, x: T) -> T where T { x } }
fn main() -> i32 {
    let s = S {};
    let d: dyn Gen = s.ref.dyn(Gen);
    d.id(42i32)
}
```

按[动态接口与环境](../docs/traits/dynamic-interfaces.md#可封装条件)（第 31 行）：“含子句参数的成员，需要在允许的使用边界兑现所需实例和调用约定。不能只登记一个普通函数地址，就承诺支持任意未来类型实参。缺少可交付入口的操作不可在该动态接口上调用。”实际 `luna check` 退出 **0**，`luna build` 报 `missing linked callee 0`。

## 对照总结

| 用例 | 规范条款 | 规范预期 | 实际 `check` | `build --opt-level 0/2` |
|---|---|---|---|---|
| `dyn` 封装局部指针逃逸函数/块（对照） | `dynamic-interfaces.md#L102` | 拒绝（`E7306` / `E7302`） | 拒绝（`E7306` / `E7302`） | — |
| `dyn` 调用 `^comptime_phase` 方法（对照） | `dynamic-interfaces.md#L27` | 拒绝 | 拒绝（`E2268`） | — |
| D28-A1：`db.same(da.ref)`（`*Self` 异构混用） | `dynamic-interfaces.md#L51` | `check` 阶段拒绝 | **误收** | LLVM 发射崩溃（`missing linked callee 0`） |
| D28-A2：`db.same(da)`（按值 `Self` 异构混用） | `dynamic-interfaces.md#L51` | `check` 阶段拒绝 | **误收** | LLVM 发射崩溃（`missing linked callee 0`） |
| D28-B：`Sensor<c.ref>.ref.dyn(Reading)` 传给裸 `dyn Reading` | `dynamic-interfaces.md#L37-L39` | 推导 `%c dyn Reading`，拒绝赋给裸 `dyn Reading` | **误收** | LLVM 发射崩溃（`missing linked callee 0`） |
| D28-C：`d.id(42i32)` 调用泛型方法 | `dynamic-interfaces.md#L31` | `check` 阶段拒绝 | **误收** | LLVM 发射崩溃（`missing linked callee 0`） |
| D28-D：`d.dup().code()`（返回 `Self` 文档正例） | `dynamic-interfaces.md#L47,L113` | 通过并再封闭返回 `dyn Dup`（退出码 `10`） | 通过 | LLVM 发射崩溃（`missing linked callee 0`） |

## 实现线索

1. **`DynCast` 丢弃运行时环境并跳过可封装检查**：[`compiler/fcu_elab/src/exprs.rs:2870-2964`](../compiler/fcu_elab/src/exprs.rs#L2870-L2964) 在构造 `dyn_ty` 时（L2938-2945）只把 `v_ty.env` 挂在裸 `TermKey::TraitObject` 的 `TypeRef.env` 上，既未在 `v_ty.env` 非空或所选 impl 携带 `quote` 环境时构造 `%c dyn Trait`（`ContextualClosure` / `Closure`），又因裸 `TraitObject` 内部不含 `Hole` 导致 [`compiler/fcu_tyres/src/unify.rs:622-625`](../compiler/fcu_tyres/src/unify.rs#L622-L625) 的 `!has_any_hole` 快路径直接判定 `TypeRef(dyn Reading, [c]) == TypeRef(dyn Reading, EMPTY)`，将环境静默擦除。同时 `emit_dyn_cast`（L2952-2962）传入空的 `&[], &[]` 句柄列表。
2. **`DynCall` 成员合法性检查与代码生成接线缺失**：在 `dyn Trait` 成员调用检查处，未拒绝非接收者位置的 `Self` 参数（`D28-A`，反而将 `Self` 替换为 `dyn Trait` 导致接受异构混用），也未拒绝含未固定泛型子句参数的成员（`D28-C`）；且 IIR/LLVM 降码端对这类 `DynCall` 均未链接合法 vtable 分派槽位，统一在后端以 `missing linked callee 0` 崩溃（包含文档正例 `D28-D` 的 `Self` 返回再封闭路径）。

**验收条件**：
- `check` 阶段即静态拒绝 D28-A1/A2（不同隐藏 `Self` 参数无同体证据）、D28-B（非空 `quote` 环境不得隐式擦除为裸 `dyn Trait`，须保留 `%c dyn Trait`）与 D28-C（`dyn Trait` 上不可调用带未固定泛型子句的方法）。
- 补齐 `dyn Trait` 合法动态分派（含 `%c dyn Trait` 环境传递与 D28-D `Self` 返回再封闭）的 vtable/IIR/LLVM 接线，或对尚未支持的 `Self` 返回再封闭路径在前端给出明确未实现诊断而非放行到 LLVM-C 发射崩溃。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。

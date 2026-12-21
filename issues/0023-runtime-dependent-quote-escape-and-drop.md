# Issue 0023 · 运行时依赖类型（`quote`/`lift`）跳过逃逸与调用点存活检查导致安全代码 UAD，且省略 `<env>` 的 `Drop` 实现被静默编译为空函数

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Use-After-Drop & Silent Drop Omission）。** 对携带 `where quote dep: lift *T` 运行时依赖参数的类型，验证器存在两项直接违反正式规范的缺陷（均可在纯 `let`、零 `var` 重绑、零 `unsafe` 代码中复现）：
1. **运行时依赖类型逃逸作用域后产生确定性 Use-After-Drop**：将 `Sensor<c.ref>`（或持有 `Sensor<c.ref>` 的闭包、`impl Drop for Res<env>`）从声明 `c` 的 `do` 块返回，在 `c` 已被析构之后继续调用 `escaped.measure()` 或触发 `Res<e.ref>.drop()`，前端零报错通过，O0 与 O2 均确定性读取已析构对象（返回 `109` / `99`）。
2. **`impl Drop for Res where quote env: lift *Env`（省略 `<env>`）静默丢弃析构体**：编译器既未拒绝该声明，又为其生成了空的 `ret void` drop 函数体，导致用户 `Drop` 逻辑完全不执行且无任何诊断。

> 注：涉及**可变 `var`** 作为 `quote` 运行时依赖参数并改绑导致身份混同及 `Drop` 错派发到另一环境的问题，因涉及语言规范层面需作者裁决的稳定性规则，已单独登记在 `tmp/flurry-design-review/DR-0001-mutable-var-runtime-dependent-identity.md`。

## 最小原生复现

### Q23-A · `Sensor<c.ref>` 逃逸 `do` 块并在 `c` 析构后调用 `measure()`（确定性 UAD）

```flurry
struct Cal { offset: i32 }
impl Drop for Cal { fn drop(*self) { self.offset.* = 99i32; } }

struct Sensor where quote cal: lift *Cal {
    value: i32,
    fn measure(*self) -> i32 { self.value.* + cal.offset.* }
}

fn main() -> i32 {
    let escaped = do {
        let c = Cal { offset: 7i32 };
        Sensor<c.ref> { value: 10i32 }
    };
    escaped.measure()
}
```

按[运行时依赖类型](../docs/type/runtime-dependent-type.md#依赖输入)与[运行时依赖类型的表示](../docs/compilation/runtime-dependent-types.md#本体与环境)：“依赖对象必须在需要它的操作处可取得，并满足相应资源有效性要求。捕获依赖不会自动延长对象或底层分配的生命。”`c` 在 `do` 块结束时已析构（`c.offset` 被 `Cal.drop` 写为 `99`），`escaped.measure()` 应触发 `E7302`。实际 `check` 通过，O0 与 O2 均输出 **109**（`10 + 99`）。

### Q23-B · `Res<e.ref>` 逃逸 `do` 块后其 `Drop` 访问已析构的依赖环境 `e`

```flurry
struct Env { id: i32, drop_log: *i32 }
impl Drop for Env { fn drop(*self) { self.id.* = 99i32; } }

struct Res where quote env: lift *Env { tag: i32 }
impl Drop for Res<env> where quote env: lift *Env {
    fn drop(*self) {
        env.drop_log.*.* = env.id.*;
    }
}

fn main() -> i32 {
    var log = 0i32;
    do {
        let r = do {
            let e = Env { id: 11i32, drop_log: log.ref };
            Res<e.ref> { tag: 1i32 }
        };
        let _ = r.tag;
    };
    log
}
```

按[自动清理](../docs/resource-management/drop-elaboration.md#清理也要满足访问前提)，“清理前，编译器检查清理动作实际读取或修改的区域……固定清理顺序不能满足依赖时，编译器拒绝该程序”。此处内层 `do` 结束时先执行 `Env.drop`（将 `e.id` 改为 `99`），外层 `do` 结束时再执行 `Res<e.ref>.drop` 读取悬垂 `env.id.*`。实际 `check` 通过，O0 与 O2 均输出 **99**。

### Q23-C · `impl Drop for Res where quote env: lift *Env` 静默生成空 `drop` 函数体

```flurry
struct Env { id: i32, drop_log: *i32 }
struct Res where quote env: lift *Env { tag: i32 }
impl Drop for Res where quote env: lift *Env {
    fn drop(*self) {
        env.drop_log.*.* = env.id.*;
    }
}

fn main() -> i32 {
    var log = 0i32;
    let e = Env { id: 11i32, drop_log: log.ref };
    do {
        let r = Res<e.ref> { tag: 1i32 };
        let _ = r.tag;
    };
    log
}
```

对照：把第 3 行写为 `impl Drop for Res<env> where quote env: lift *Env` 时，O0 与 O2 均输出 **11**；省略 `<env>` 写成 `impl Drop for Res where quote env: lift *Env` 时，`check` 零报错通过，O0 与 O2 均输出 **0**。`luna dump --emit llvm --opt-level 0` 显示编译器直接生成了空函数体：

```llvm
define fastcc void @_FL3DP24_D1_dep_struct_drop_basicT3_ResN4_dropG1_...(ptr %0, ptr nonnull %1) #0 {
entry:
  %local_1 = alloca ptr, align 8
  %local_0 = alloca ptr, align 8
  store ptr %0, ptr %local_0, align 8
  store ptr %1, ptr %local_1, align 8
  ret void
}
```

## 正反对照组

| 用例 | 行为 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 同作用域不同依赖对象赋值（对照） | `let s2: Sensor<c2.ref> = s1;` | 拒绝（`E2202`） | 拒绝（`E2202`） | — |
| 同名局部遮蔽依赖对象赋值（对照） | 内层 `let c = ...; let s2: Sensor<c.ref> = s1;` | 拒绝（`E2202`） | 拒绝（`E2202`） | — |
| 普通指针 `do` 块逃逸（对照） | `let p = do { let x = 42; x.ref }; p.*` | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| `Sensor<c.ref>` 逃逸 `do` 块并调用方法（Q23-A） | `escaped.measure()` | 拒绝（`E7302`） | **误收** | `109` / `109`（UAD） |
| 闭包捕获 `Sensor<c.ref>` 逃逸 `do` 块 | `let f = do { let c = ...; let s = Sensor<c.ref> ...; \|\| s.measure() }; f()` | 拒绝（`E7302`） | **误收** | `109` / `109`（UAD） |
| `Res<e.ref>` 逃逸 `do` 块后析构（Q23-B） | `Res<e.ref>.drop()` 读已析构 `e` | 拒绝（`E7302`） | **误收** | `99` / `99`（UAD） |
| 显式 `impl Drop for Res<env>`（对照） | 合法同作用域析构 | 通过并执行 `drop` | 通过 | `11` / `11` |
| 裸头 `impl Drop for Res where quote env`（Q23-C） | 省略 `<env>` 的 `Drop` 实现 | 明确报错拒绝（或正确绑定） | **误收** | `0` / `0`（静默空 `ret void`） |

## 形式化判据与实现线索

对任意携带运行时依赖 substitution $\sigma$ 的值 $v : \mathrm{TypeRef}(\mathrm{core}, \sigma)$，每个由 $\sigma$ 绑定的局部依赖项 $r \in \mathrm{dom}(\sigma)$ 都是 $v$ 的外部可达依赖边（强度至少为 `Alive`）。在任意使用点（包括调用需要该环境的方法以及执行需要该环境的 `Drop`），以及跨作用域出口，均须满足 $\mathrm{Alive}(S, r)$。Z3 模型 `tmp/formals/deep-audit/verify_connect_and_dep.py` 验证了当 $d_c = 1 > d_r = 0$ 且验证器不检查 `env_arguments` 与依赖项存活时，必然出现 `alive_at_use = false` 反例。

实现线索：
1. **调用点未校验 `env_arguments` 的存活状态**：[`compiler/fcu_verify/src/memory_effects.rs:2704-2706`](../compiler/fcu_verify/src/memory_effects.rs#L2704-L2706) 在处理 `ExprView::Call` 时仅遍历调用 `self.eval_expr(state, e)`，**既未保存 `env_deps` 也未调用 `self.check_dep_valid(state, dep, expr)`**；且方法签名里 `quote` 隐藏环境参数的 `read`/`write` 足迹未通过 `env_arguments` 重定位校验。
2. **构造与析构未传播 `TypeRef.env` 的依赖边**：在构造 `Sensor<c.ref> { ... }`（`ExprView::Record`）及作用域退出生成 `Drop` 清理检查时，未将 `TypeRef.env` 指向的局部 `RuntimeAtom`（对应 `c`）作为 `ViewDep` 附着到值与清理动作上，导致 `Sensor<c.ref>` 离开 `c` 的 `do` 块或触发 `Drop` 时完全绕过 `E7302` / `E7306`。
3. **裸头 `impl Drop for Res where quote env` 的静默退化**：当 `impl` 目标写为未显式应用 `<env>` 的参数化名义类型 `Res` 时，前端未拒绝缺失的参数列表，却在 drop glue 实例化/查找时未命中用户方法体，落回空函数体（`ret void`）。

**验收条件**：
- 为带有非空 `TypeRef.env`（指向局部绑定）的值建立与传递 `ViewDep`，并在 `ExprView::Call` 的 `env_arguments` 交付点与 `Drop` 清理点执行 `check_dep_valid`（以及函数/块逃逸检查），使 Q23-A、Q23-B 及闭包包装变体均报 `E7302`（函数逃逸报 `E7306`）。
- 对 `impl Drop for Res where quote env: lift *Env`（省略类型实参 `<env>`）要么在 elaboration 阶段明确拒绝（缺少类型/依赖实参），要么正确绑定并执行用户 `Drop` 函数体，绝不允许静默编译成空 `ret void`。
- 合法同作用域使用（`c` 先于 `Sensor<c.ref>` 声明且晚于其使用/析构）与全局默认分配器 `DefaultAllocator.default` 继续通过且零误报。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 0` 实测确认。

# Issue 0032 · LLVM `memory(argmem: readwrite)` 误标于二级指针解引用、嵌套指针 `Drop` 与 `quote` 环境，导致合法安全程序在 O2 下静默删写

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（O0 vs O2 Silent Miscompilation on 100% Valid Safe Programs）。** 对完全合法、零 `unsafe` 的普通 Flurry 程序，只要函数通过**二级指针**（`pp: **i32` 执行 `pp.*.* = 42`）、**包含指针字段的值参数析构**（`fn take_one(a: Bomb)` 其 `Bomb.drop(*self)` 写 `self.log.*.*`）、**`quote` 运行时依赖环境内的嵌套指针**（`env.out.*.* = 42`）或**单次 `direct_passing` 返回带 `Drop` 结构体**写入外部存储，前端和验证器都会错误地为其发射 LLVM 函数属性 **`memory(argmem: readwrite)`**。在 LLVM LangRef 语义下，`argmem` 仅覆盖直接以指针形参为基址的内存，不包含从参数内存中加载出来的二级指针目标；因此 LLVM O2 合法地认定调用不可能修改调用方的局部 `var`，直接将整个调用或写回优化删除，导致 **O0 返回正确结果（`42` / `1`）而 O2 静默返回 `0`**。

## 最小原生复现

### M32-A · 二级指针写入（8 行合法代码：O0 = `42`，O2 = `0`）

```flurry
fn write_pp(pp: **i32) {
    pp.*.* = 42i32;
}

fn main() -> i32 {
    var x = 0i32;
    let p = x.ref;
    write_pp(p.ref);
    x
}
```

- **规范预期**：O0 与 O2 均返回 **42**。
- **实际结果**：O0 = **42**，O2 = **0**。
- **O0 LLVM IR 证据**：
  ```llvm
  define fastcc void @_FL3FP19_M_argmem_double_ptrN8_write_pp...(ptr noalias captures(none) %0) #1
  attributes #1 = { nofree nosync nounwind willreturn memory(argmem: readwrite) ... }
  ```
  `write_pp` 的唯一形参 `%0` 是指向 `p` 的 `**i32`，但写操作 `pp.*.* = 42` 写入的是从 `%0` 加载出的 `p` 所指的 `x`（而非 `%0` 自身指向的槽位）。在 `memory(argmem: readwrite)` 声明下，LLVM O2 合法地证明 `write_pp(p.ref)` 不能修改 `x`，进而把 `main` 折叠为 `ret i32 0`。

### M32-B · 普通函数按值接收带 `Drop` 结构体（9 行合法代码：O0 = `1`，O2 = `0`）

```flurry
struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
fn take_one(a: Bomb) -> i32 { a.id }

fn main() -> i32 {
    var drops = 0i32;
    let _ = take_one(Bomb { id: 5i32, log: drops.ref });
    drops
}
```

- **规范预期**：`take_one` 退出时执行 `Bomb.drop`，O0 与 O2 均返回 **1**。
- **实际结果**：O0 = **1**，O2 = **0**。
- **O0 LLVM IR 证据**：
  ```llvm
  define fastcc void @...BombN4_drop...(ptr noalias captures(none) %0) #1
  define fastcc i32 @...take_one...({ i32, ptr } %0) #1
  attributes #1 = { nofree nosync nounwind willreturn memory(argmem: readwrite) ... }
  ```
  两重错误叠加：(1) `Bomb.drop(*self)` 写入的是二级指针 `self.log.*.*`，却被标为 `memory(argmem: readwrite)`；(2) `take_one({ i32, ptr } %0)` 的形参甚至是**按值聚合 `{ i32, ptr }`**（连 `ptr` 形参都不是！），却因 `Drop` 传播继承了 `memory(argmem: readwrite)`，导致 LLVM O2 认定 `take_one` 不访问任何外部内存而把 `drops` 直接常量折叠为 `0`！

### M32-C · `quote` 运行时依赖环境写入嵌套指针（O0 = `42`，O2 = `0`）

```flurry
struct Env { out: *i32 }
struct Res where quote env: lift *Env {
    v: i32,
    fn touch(*self) { env.out.*.* = self.v.*; }
}

fn main() -> i32 {
    var x = 0i32;
    let e = Env { out: x.ref };
    let r = Res<e.ref> { v: 42i32 };
    r.touch();
    x
}
```

- **规范预期**：O0 与 O2 均返回 **42**。
- **实际结果**：O0 = **42**，O2 = **0**。

## 正反对照组

| 用例 | 写入路径 | 预期 | O0 | O2 |
|---|---|---|---|---|
| 按值单指针结构直接写入（对照） | `fn write_wrap(w: Wrap) { w.p.* = 42; }` | `42` | `42` | `42`（已正确降为非 `argmem`） |
| `direct_passing` 直接返回 `*i32`（对照） | `effect sink() -> *i32; sink()#.* = 42;` | `42` | `42` | `42` |
| **二级指针写入（M32-A）** | `fn write_pp(pp: **i32) { pp.*.* = 42; }` | **42** | `42` | **`0`**（静默删写） |
| **按值接收带 `Drop` 结构体（M32-B）** | `fn take_one(a: Bomb) -> i32`（`Bomb.drop` 写 `self.log.*.*`） | **1** | `1` | **`0`**（静默删 `Drop` 副作用） |
| **`quote` 环境嵌套指针写入（M32-C）** | `env.out.*.* = self.v.*` | **42** | `42` | **`0`**（静默删写） |
| **单次合法 `direct_passing` 返回 `Bomb`** | `let a = get_bomb()#; a.id` | **1** | `1` | **`0`**（静默删 `Drop` 副作用） |

## 形式化判据与实现线索

按 LLVM LangRef `memory(...)` 规范，函数可安全标注 `memory(argmem: read)` 或 `memory(argmem: readwrite)` 的必要条件是：**全部外部内存读写仅直接基于函数自身的指针型（`ptr`）形参偏移（单级解引用），绝不包含经由从参数内存中加载出的任何嵌套指针（如 `**T`、`*StructWithPtr`、`*Vec<T>` 堆缓冲区、`*Env` 内嵌指针）的二次解引用，也不包含按值聚合形参（`{ i32, ptr }`）中的指针读写。**

实现根因位于 `compiler/fcu_verify/src/memory_effects.rs` 与 `compiler/fcu_iir/src/llvm_emit.rs`：

1. **[`memory_effects.rs:1335-1370`](../compiler/fcu_verify/src/memory_effects.rs#L1335-L1370)** 仅用 `type_is_pointer(self.pt.fcu, loc.ty.core)` 判断 `Param` 是否可标为 `ArgMemRead` / `ArgMemReadWrite`，完全没有区分**单级直接解引用**（`*i32` / `*PlainStruct` 的自身字段）与**多级间接解引用**（`**T` 的 `pp.*.*` 或 `*Bomb` 的 `self.log.*.*`，包括通过 `Projection::Deref` 或被指向类型包含嵌套指针/视图/堆分配的访问）。只要经过第二次解引用（通过从参数内存中 load 出的指针读写），`Read` 必须至少提升为 `MemoryEffect::ReadOnly`，`Write`/`Kill` 必须提升为 `MemoryEffect::Unknown`（禁止 `memory(argmem: ...)`）。
2. **[`memory_effects.rs:1371-1383`](../compiler/fcu_verify/src/memory_effects.rs#L1371-L1383)** 对 `FootprintRootKind::EnvParam` 无条件发射 `ArgMemRead` / `ArgMemReadWrite`，同样未检查二级解引用或非直接 `ptr` 载体（导致 M32-C）。
3. **聚合参数与 `Drop` 摘要合并**：当函数 `take_one(a: Bomb)`（形参为 `{ i32, ptr }` 而非 `ptr`）或 `direct_passing` 调用隐式 `Bomb.drop` 时，将 `Bomb.drop` 的 `ArgMemReadWrite` 直接并入 `take_one` 的 `MemoryEffect`（而未因 `take_one` 形参非直接 `ptr` 降级为 `MemoryEffect::Unknown`），导致 [`llvm_emit.rs:102-103`](../compiler/fcu_iir/src/llvm_emit.rs#L102-L103) 给没有对应直接指针形参的函数发射了 `memory(argmem: readwrite)`。

**验收条件**：
- 只有当所有读写足迹均被证明为对函数直接 `ptr` 形参的**单级直接内存访问**（无二级 `Deref`、无嵌套指针字段解引用、无按值聚合形参内嵌指针、无间接 `Drop` 写二级指针）时，才允许生成 `MemoryEffect::ArgMemRead` / `ArgMemReadWrite`（进而发射 LLVM `memory(argmem: ...)`）；否则读升格为 `ReadOnly`、写升格为 `Unknown`。
- M32-A、M32-B、M32-C 及单次 `direct_passing` `Bomb` 在 O0 与 O2 下均返回完全一致的预期结果（`42`、`1`、`42`、`1`），且 `read_pp(pp: **i32)` 不再携带错误的 `memory(argmem: read)`。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `build --opt-level 0/2` 及 `dump --emit llvm --opt-level 0` 实测确认。

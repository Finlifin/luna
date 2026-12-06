# `static_def`（`static id : type_expr (= init_expr)?`）语义与全链路实现分工方案（2026-11-21）

> 编写者：hydrogen（仅分析与设计；依据 `docs/grammar/syntax`、`docs/resource-management/bindings.md`、`compiler/lex/src/token.rs` 及各层现有 `ConstDef` 路径梳理）

## 1. 语法与语义定位

- **语法产生式**（已写入 `docs/grammar/syntax:334, 371` 与 `docs/resource-management/bindings.md:15`）：
  ```text
  static_def -> static id : expr (= expr)?
  ```
  作为 `definition`，支持前导可见性修饰（`pub` 等，经 `visibility_definition`）与属性前缀（`^attr`）。
- **与 `const` / `ConstAddress` 的本质区别**：
  - `const` 是编译时值；对其 `.ref` 生成只读 `.rodata` 地址（`K::ConstAddress`）。
  - `static` 是具有静态生存期的**全局运行时存储位置**；每次读取或 `.ref` 均指向同一静态实体，且允许省略 `= init_expr`（初始未初始化，需经写入初始化或 `unsafe` 契约访问）。
- **阶段、纯度与清理边界**：
  - 属于运行时存储：`comptime` 阶段禁止读写或取 `.ref`（`PhaseMismatch`）。
  - 读写共享 `static` 带外部状态效应，不满足运行时 `pure`（P4）；跨线程访问需经同步抽象或 `unsafe` 边界（线程局部语义可通过后续 `^attrs` 属性扩展）。
  - 具有静态生存期，不在函数/作用域退出时自动 `Drop`。

---

## 2. 按现有团队边界的编译器全链路改动清单

按 `issues/index.md` 中三方互不重叠的文件边界划分：

### 2.1 前端语法与降码（`Carbon` 负责边界）
1. **词法**：`compiler/lex/src/token.rs` 已内置 `TokenKind::Static`（`"static"`），无需新增 token。
2. **AST & 解析**：
   - `compiler/ast/src/lib.rs`：新增 `NodeKind::StaticDef`（子节点布局：`(id, type_expr, optional init_expr)`）。
   - `compiler/parse/src/items.rs` & `fragment.rs`：参照 `try_const_def` 实现 `try_static_def`，注意 `:` 为必选、`= init_expr` 为可选。
3. **名称解析与 HIR**：
   - `compiler/resolve/`（`ast_scanner.rs` 等）：收集 `StaticDef` 为包/模块级具名绑定。
   - `compiler/hir/` & `compiler/ast_lowering/`：新增 `ItemKind::Static(...)`（携带 `Ty` 与可选 `init: Option<BodyId>`），在 `fmt/` 与 `anar/` 补齐新 `NodeKind` 匹配。

### 2.2 NIR、Elaboration 与 Comptime 拒绝（`Astra` 负责边界）
1. **NIR**：
   - `compiler/nir/src/program.rs`：新增 `Static` 声明表（`declaration: DeclarationId`, `ty: Term`, `initializer: Option<Expr>`）及 `ExprKind::Static(DeclarationId)` / `Place` 全局根（或 `StaticAddress(DeclarationId)`）。
   - `compiler/nir/src/phases.rs`：标记 `Static` 为 `Sort::Runtime` 存储；`comptime_only` 阶段明确拒绝访问。
2. **Elaboration**：
   - `compiler/elaboration/src/program/`：先检查标注类型 `type_expr`（须满足有效运行时表示 `Fixed`）；若存在 `= init_expr`，按 comptime 常量求值并校验类型匹配（禁止运行期非常量构造器）。
   - 解析左值写入、`static_id.ref`（产生 `*T`）及右值读取（要求 `Copy` 或明确转移/借用契约）。
3. **Comptime VM**：
   - `compiler/comptime_interpretor/` & `comptime_compiler/`：对 `Static` 访问返回 `ErrorKind::PhaseMismatch` / `Unsupported`（与 `ConstAddress` 一致）。

### 2.3 程序验证与 LLVM Host 后端降码（`Neon` 负责边界）
1. **程序验证（`compiler/program_verification/`）**：
   - 读写 `static` 视为外部可变内存效应，拒绝 `pure`（P4）函数直接访问。
   - 未带 `= init_expr` 的 `static` 在未证明初始化前禁止安全路径读取；全局存储不做自动 `Drop`。
2. **LLVM Host 后端（`compiler/luna/src/host/llvm/`）**：
   - 在模块顶层发射 `internal global <Ty> <const_init>`（有 `= init_expr` 时复用 `pointers.rs::const_eval` 生成常量初始值；省略 `= init_expr` 时发射 `undef` 或 `zeroinitializer` 配合未初始化契约）。
   - 读取/写入/取址直接以该 `@flurry_static_<pkg>_<local>` 的 `ptr` 作为全局槽位地址。

---

## 3. 待作者进一步确认的语义细节（如后续需要收紧）

1. **默认可写性与 `let`/`var` 区分**：`static` 默认允许在有写权限/`unsafe` 边界下写入，还是需要区分不可变 `static` 与可变 `static`？
2. **未初始化 `static` 的读取规则**：省略 `= init_expr` 时，是否强制要求在 `unsafe` 块内读写，还是允许依赖全局初始化流分析证明？
3. **线程局部（TLS）**：后续是否通过 `^attrs` 属性（如 `^attrs.thread_local`）区分进程全局与 `thread_local`？

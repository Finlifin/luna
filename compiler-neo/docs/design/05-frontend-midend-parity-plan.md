# `compiler-neo` 前中端 Stage-0 语义对齐与 M1/M2/M3 自举推进计划

本文档对照 `dev` 分支上近期落地的 Stage-0 关键语言语义与验证器修复（`23c275d8`..`87e68f6c`），以及 `compiler-neo/README.md` 记录的 Wave 7 M1/M2/M3 自举实测缺口，逐项映射到 `compiler-neo/{lex,syntax,resolve,hir,pool,body_ir,fcu,resolution,comptime,elab,verify,iir}/src/` 的具体模块与代码位置，并给出分阶段修复批次与验证闸门。

> **信任基与资源铁律（`AGENTS.md` §1、§5、§6）**
> 1. 所有开发期检查、格式校验、单元测试与 Stage-1 构建**严格使用 Stage-0（`./target/release/luna`）**；Stage-1 仅作为被测对象运行 M1/M2/M3 诊断与回归测量。
> 2. 严禁在 `.fl` 中为 Stage-0 缺陷编写绕过/阉割补丁；发现 Stage-0 缺陷立即上报并提交最小复现。
> 3. 所有 `luna` 并发度上限为 `-j 4`，执行前检查 `free -m`（要求可用内存 `>= 4096 MiB`），显式带 `timeout 600`；Rust 侧构建仅通过 `python3 -B development/cargo.py` / `development/check.py`。
> 4. 严禁修改 `compiler/`、`library/`、`compiler-neo/iir/src/pipeline.fl`、`compiler-neo/backend_llvm/`、`compiler-neo/docs/papers/` 与 `compiler-neo/docs/design/01..04*.md`（注：按 #15 专项授权，仅允许对 `compiler-neo/{base,driver,iir/src/cgu.fl}` 与 `packages/index_vec/src/primary.fl` 应用 DR-0021 / `#0422` 合规迁移）。

---

## 1. Stage-0 近期提交 vs `compiler-neo` 逐项源码审计矩阵

基线提交范围：`23c275d8`（`Eq`/`ComptimeEq`）至 `87e68f6c`（纯上下文闭包禁止捕获可析构值），含 Wave 7 合并提交 `4c86c4ea` 与 `1c5d7311`。

| # | Stage-0 提交 | 权威语义契约 | `compiler-neo` 现状与精确代码锚点 | 对齐状态 | 目标修改文件 |
|---|---|---|---|---|---|
| P1 | `87e68f6c`<br>纯上下文闭包禁止捕获可析构值 | 1) 闭包签名为 `pure fn`（含 `%c pure fn` 推导/晋升）时，所有捕获环境类型均不得隐式 `Drop`（违反报 `E2202`）。<br>2) `ContextualClosure` 若签名为 `PureFunction`，即使上下文 `c: Type.vars.Closure` 抽象，也判定 `needs_drop = false`；抽象非纯 `%c fn` 保持保守 `needs_drop = true`（保障 `#0422` `'drop_outcomes` 健全性）。 | 1) `elab/src/closures.fl:225-249`：`closure()` 仅构造普通 `RawTermTag.function` 并检查 `known_plain`（`E2260`），未在目标为 `RawTermTag.pure_function`（或纯上下文闭包）时拒绝可析构捕获（`E2202`）。<br>2) `resolution/src/fields.fl:21-33`（`closure_fields`）：遇到 `RawTermTag.contextual_closure` 且 `context` 非 `closure_context_value` 时一律返回 `unresolved: true`，不检查 `extra_word(context, 1usize)` 是否为 `RawTermTag.pure_function`；`resolution/src/resources.fl:200-206` 据此将 `%c pure fn` 也保守标为 `needs_drop = true`。 | **缺失（高优先）** | `compiler-neo/elab/src/closures.fl`<br>`compiler-neo/resolution/src/fields.fl`<br>`compiler-neo/resolution/src/resources.fl` |
| P2 | `8141c144`<br>`expr'drop_outcomes` 清理效果投影 | `'drop_outcomes` 作为非移动、非调用、非析构的 `MemoryEffect` 投影贯通前端/HIR/BodyIR/FCU/验证器；分支敏感清理校验；调用点按实际实参实例化 `DropGlue`（无析构类型产生空效果，抽象 `%c fn` 保持潜在析构，未知析构不推断纯度，不授权回调或无关 `system()`）。 | Wave 7 已先于 Stage-0 实现主体链路：`hir/src/{ir.fl:113,take_view.fl:30}`、`elab/src/{infra_contracts.fl:637,expr_inline.fl:338}`、`verify/src/{places.fl:322,contracts.fl:614,drop_effects.fl:570-657,memory_effects.fl:908-957,1370-1375,purity_stack.fl:263,graphs.fl:102,191,affine_cleanup.fl:863,1372}`。<br>**剩余边界**：① 联动 P1 对 `%c pure fn` vs `%c fn` 的 `needs_drop` 区分；② 核验 `OptionalOps`/`ErrorResultOps`（`8141c144` 已合入 `library/`）在 Stage-1 下 0 错通过，以及未知/多态析构调用点不误放宽为 `ReadOnly`。 | **基本就绪（需联动 P1 并核验边界）** | `compiler-neo/verify/src/drop_effects.fl`<br>`compiler-neo/verify/src/memory_effects.fl`<br>`compiler-neo/verify/src/oracle.fl` |
| P3 | `bf17f764`<br>`*!E T` 错误结果原位借用模式 | 匹配 `*!E T` 时 `value!` 绑定 `*T`、`error e`（单错误或具名成员）绑定 `*E`，不拷贝载荷到栈临时量；多错误通配绑定 `*![E1, E2] T` 报 `E2236`；`verify` 保留 scrutinee 指针溯源，且 `affine_cleanup` 不对借用匹配安排析构。 | 主体已在 Wave 7 落地：`elab/src/patterns.fl:368-422`（`error_pattern`）、`verify/src/memory_flow.fl:565`、`iir/src/lower_control.fl:412`。<br>**差异缺口**：① `elab/src/patterns.fl:379-380` 仅检查 `RawTermTag.error_qualified`，未覆盖 `deferred_error_result`（如 `*!DecideAllocErr(alloc) T`）；② 多错误通配绑定在 `borrowed.is_some()` 时走 `patterns.fl:411` 的 `ElabErr.InvalidPattern`，未显式发射诊断码 `E2236`；③ 核验 `verify/src/affine_cleanup.fl` 对 `*!E T` 借用分支的防误析构守卫。 | **局部缺口（中优先）** | `compiler-neo/elab/src/patterns.fl`<br>`compiler-neo/verify/src/affine_cleanup.fl` |
| P4 | `1addd3a6`<br>非 `lift` 名义类型 `quote` 参数域校验（#0424） | 名义类型参数无论写作 `quote owner: lift *u32` 还是 `quote owner: *u32`，形成 `Slot<value.ref>` 或传入全局 `static` 时均须校验实参载体域匹配，不匹配报 `E2202`。 | 1) `elab/src/infra_binders.fl:429-447` 已在 `bind_arguments` 中对 `lift_op` 做可选解包，但需确认局部与全局 `RuntimeGlobal` 路径均发射 `E2202` 而非裸 `TypeMismatch`。<br>2) **明确缺陷**：`elab/src/expr_type_app.fl:50`（`quoted_input`）硬性要求 `fc.pool.tag_of(domain.core) == .lift_op`，直接拒绝所有未标 `lift` 的名义 `quote` 参数！需改为可选解包 `lift_op` 并按实际域校验。 | **存在明确缺陷（高优先）** | `compiler-neo/elab/src/expr_type_app.fl`<br>`compiler-neo/elab/src/infra_binders.fl`<br>`compiler-neo/elab/src/expr_runtime.fl` |
| P5 | `ca8d9d1e`<br>非携带类型证明空 `value'reach`（#0423） | 1) 结构化闭环失败判断 `type_is_proven_noncarrying` 覆盖标量、纯函数指针、元组/记录/数组/可选/错误结果、无携带捕获闭包以及无 `quote` 运行时参数的具体 `struct`/`enum`/`union`/`newtype`。<br>2) `verify_separated` 在源对检查**之前**先判断 `empty_carried`（避免按值拷贝的非携带结构因携带局部变量来源而误报 `E7307`）。<br>3) 直接检查 `Closure` 字面量捕获绑定/初值。 | 1) **顺序缺陷**：`verify/src/memory_effects.fl:809-818` 仅在 `(from.is_empty() or to.is_empty())` 分支内调用 `empty_carried()`！当按值传递的非携带结构体/闭包保留有局部来源时 `from` 非空，会跳过 `empty_carried` 直接落入 `require_separation` 误报 `E7307`。<br>2) **覆盖与健全性缺口**：`verify/src/element_origins.fl:39-95`（`dependency_free`）未覆盖 `RawTermTag.error_qualified` / `deferred_error_result`；未对含 `quote` 运行时参数（绑定全局单例导致 `env` 为空）的 `nominal` 闭环返回 `false`；`empty_carried` 未直接检查 `BodyExprView.closure` 的捕获实参类型。 | **存在明确缺陷（高优先）** | `compiler-neo/verify/src/memory_effects.fl`<br>`compiler-neo/verify/src/element_origins.fl` |
| P6 | `49595386`<br>完全具体调用点尊重具体 trait impl 契约 | 当调用点完全 ground（如 `Array<u32, 4>[i]` 调用 `impl Index<usize> for Array<T, N>`，其具名接口声明 `where outcomes read(self)`）时，应采用具体 `impl` 方法的接口契约而非退化到未标注的 trait 声明 `Index.index`（消除不可变 `static Array` 索引误报 `E7305`）；多态/非 ground 调用仍按 trait 声明约束，且永不内联 trait impl 私有体摘要（遵循 DR-0013）。 | `verify/src/calls.fl:25-34`（`target`）与 `verify/src/memory_effects.fl:860-871`（`invoke`）：对于 `.call_witness(w)` 或 `.call(.method { member, ... })`，`Call.read` 始终把 `callee` 设为 trait 声明的 `member`，`invoke` 始终对 trait `member` 调 `oracle.resolve(...)`，未在 `site.witness` 指向具体 `frozen_impl`/`mounted_named_impl` 且调用参数完全 ground 时解析具体 `impl` 方法的公开接口契约。 | **缺失（高优先）** | `compiler-neo/verify/src/calls.fl`<br>`compiler-neo/verify/src/memory_effects.fl`<br>`compiler-neo/verify/src/oracle.fl` |
| P7 | `67c632ba`<br>DR-0016 `static` 纯度分类与 `KillAllocation` 深度上限 | 1) 区分 `Immutable` / `InteriorMutable` / `Mutable`（`static var`）/ `Volatile` 静态存储：`pure fn` 仅允许读取已初始化、非 volatile、可证无内部可变性的非名义 `static`，其余报 `E7501`；对 `Immutable static` 在直接与跨过程路径强制只读溯源（写入报 `E7305`）。<br>2) `type_has_interior_mutability` 无名表闭环失败（名义类型/指针/闭包/trait object/不透明 NF 一律视为可能含内部可变性）。<br>3) `KillAllocation` 保留外层分配深度上限，`KillInterior` 保持深杀。 | 1) `verify/src/graphs.fl:31-38`（`immutable_storage`）仅把 `.const_def` 视为不可变存储，未把不可变非 `var` 非内部可变 `.static_def` 纳入只读保护（`E7305`）和 `pure fn` 只读白名单，也未将 `static var` / 名义 `static` 区分开处理（`E7501`）。<br>2) 需核验 `verify/src/graphs.fl:470-500` 与 `places.fl` 对 `KillAllocation` vs `KillInterior` 的深度边界。 | **缺失（中优先）** | `compiler-neo/verify/src/graphs.fl`<br>`compiler-neo/verify/src/memory_effects.fl`<br>`compiler-neo/verify/src/purity_stack.fl` |
| P8 | `23c275d8` + `aef9ad67`<br>`==`/`!=` 走 `Eq`/`ComptimeEq` 与双侧枚举简写上下文推导 | 1) 非标量 `==`/`!=` 在 runtime 走 `builtin.Eq`，在 comptime 走 `meta.ComptimeEq`；支持 `ne` 缺省回退 `not eq(...)`、递归元组逐元素比较、非 `Eq` 报 `E2269`。<br>2) `==`/`!=` 左右两侧均保留枚举 `.variant` / `.group.variant` / `.variant(args)` 简写的上下文期望类型（如 `policy == .editor`、`.editor == policy`、`opt == .unicode`、`e == .num(23)`）。 | 1) `elab/src/expr_overloads.fl:26-35,97`：`binary_operation("==" \| "!=")` 固定查 `"Eq"`，未按 `self.phase() == .comptime_phase` 切换到 `"ComptimeEq"`；需核验 `ne` 默认方法回退及元组逐元素 `==`/`!=`。<br>2) `elab/src/operators.fl:344-365`：仅对右侧 `self.kind(b) matches .null_val or .symbol` 传期望类型 `t`，遗漏左侧 `.symbol`（`.editor == policy`）、双侧带载荷简写 `.num(23)`（`HirExprTag.call`）以及分组简写 `.group.variant`（`HirExprTag.projection`）。 | **局部缺口（高优先）** | `compiler-neo/elab/src/operators.fl`<br>`compiler-neo/elab/src/expr_overloads.fl` |
| P9 | `1c5d7311`<br>Wave 7 `library` 与 `index_vec` 契约合并 | `builtin.control.runtime_abort` 与 `std.mem.deliver_alloc` 带 `empty_effect()`，`OptionalOps.copied` 带 `&self'reach`，`VecDeque`/`stm`/`index_vec` 契约更新。 | 已合并进 `library/` 与 `packages/index_vec/`；待 `[silver-merged]` 后由实测 Stage-1 M1/M2 验证是否全部 0 错。 | **待实测确认** | 验证回归（不修改 `library/` 除非确有语义缺口） |

---

## 2. M1 / M2 / M3 实测基线与差异追踪

### 2.1 历史 Wave 7 参考基线（`compiler-neo/README.md`，提交 `667cd02f4`）

在 Wave 7 中，未打四份补丁的原始 `library` 报 `E7308 × 19`、`E7306 × 1`、`E7302 × 2`；打补丁后 M1 0 错，M2 六包在测试运行前共报 108 条错误：

| 里程碑 / 目标 | Wave 7 (`667cd02f4`, 带 4 补丁) 错误数 | 当前 `dev` HEAD（合入 `silver-desktop` 后）实测错误数 | 主要诊断码与根因分类 |
|---|---:|---:|---|
| M1: `hello_std.fl` (`--sysroot library`) | 0（原样 22） | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/index_vec` | 4 | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/hash_kit` | 1 | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/source_map` | 6 | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/soa_kit` | 51 | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/diagnostic` | 13 | *待 `[silver-merged]` 后实测* | *待实测* |
| M2: `packages/llvm_kit` | 33 | *待 `[silver-merged]` 后实测* | *待实测* |
| M3: `compiler-neo --workspace` | *待测* | *待 M1/M2 清零或大幅收敛后实测* | *待实测* |

> **注意**：`ca8d9d1e` 已明确说明 `issues/0423-empty-carried-record/{vec-contract.patch,deque-contract.patch}` 在 Stage-0 侧暂缓应用（因部分调用方传递真携带类型如 `String`/`ReadyRoot`），因此合入后的 `library/` 已包含 `0419`、`0422` 与 `1c5d7311`，但不包含 `vec-contract.patch`/`deque-contract.patch`；实测 M1 时需区分 `vec`/`deque` 既有契约与本次新增诊断。

### 2.2 `dev` HEAD（`0e40cb28`）Stage-0 构建 Stage-1 实测阻塞（Batch 0）

在 `0e40cb28`（合并 `codex/silver-desktop` 且刷新 `./target/release/luna` 后，可用内存 `26,884 MiB`）执行：

```sh
timeout 600 ./target/release/luna build compiler-neo/luna --sysroot library --cache-dir /tmp/luna-neo-fe-cache -j 4 -o /tmp/luna-neo-fe-stage1
```

退出码 `1`（耗时 13s），共报告 **858 条结构化诊断**，使 Stage-1 尚无法生成。逐类核验并制作独立最小复现（`/tmp/stage0-repros/bug{1..4}_*.fl`）后，确认根因分为**五项 Stage-0 / `library/` 回归缺陷**（受信任基铁律约束，严禁在 `.fl` 绕过）以及**一批 `compiler-neo`/`packages/index_vec` 合法 DR-0021 / `#0422` 迁移项**：

| 类别 | 数量 | 错误码 | 最小复现与根因 | 归属 |
|---|---:|---|---|---|
| **Stage-0 Bug 1** | 440（+ 约 100 级联 `E2202`/`E2236`/`E2262`/`E2269`） | `E2211` | `23c275d8` 将 `==`/`!=` 路由到 `Eq.eq(*self, *other)` 时对 `^attrs.packed.byte` 字段（如 `TypeRef.core`、`FlimgHeader.chunk_table_checksum`）直接取对齐指针，未先加载到栈临时量。复现：`/tmp/stage0-repros/bug1_packed_eq.fl`。 | Stage-0 (`compiler/fcu_elab/src/exprs.rs`) |
| **Stage-0 Bug 2** | 14（`E7501` × 6 + `E7504` × 8） | `E7501`、`E7504` | `23c275d8` 将派生 `Eq` 枚举（`TokenKind.eof`、`Frame.block`、`RuntimeAtomKind.bound_var`）与 `?u8` / `SourceFileId` / `Rational` 的 `==`/`!=` 路由到 `Eq.eq`，而 `builtin.Eq` / `impl Eq for ?T` / `derive Eq` 缺少只读 `outcomes read(self, other)` 契约，导致 `fcu_verify` 判为 `system()` 副作用，破坏 `pure fn`、`assumes` 与 `asserts`。复现：`/tmp/stage0-repros/bug2_pure_eq.fl`。 | Stage-0 + `library/{builtin,meta}` |
| **Stage-0 Bug 3** | 13 | `E2269` | `SizedInt`（如 `u4`）缺少 `Eq` 实现，`?u4 == 1u4`（`comptime/src/{val.fl:74,audit.fl:126}`）被拒。复现：`/tmp/stage0-repros/bug3_sized_int_eq.fl`。 | Stage-0 + `library/builtin` |
| **`library/` Bug 4** | 6 | `E7305` | `85186dae` 遗漏 `library/builtin/mem/array.fl:175` `Array<T, N>.as_slice(*self)` 的 `where outcomes read(self)`，导致 `packages/hash_kit/src/crc32.fl:64-65` 与 `packages/unicode_kit/src/lookup.fl:37-43` 对不可变 `static Array` 调用 `.as_slice()` 报 `E7305`。复现：`/tmp/stage0-repros/bug4_array_as_slice.fl`。 | `library/builtin/mem/array.fl` |
| **Stage-0 Bug 5** | 18 | `E2271` | `luna_hir` 内 `derive SoaRecord for Link` 经 `packages/soa_kit/src/record.fl:115` 调 `meta.structs.field_ptr(src_ptr, sym)` 时，可见性检查误用 `soa_kit` 而非 `derive` 站点的 `luna_hir` 包，拒绝访问同包私有字段。复现：`./target/release/luna check compiler-neo/hir --sysroot library -j 4`。 | Stage-0 (`meta.structs.field_ptr` / derive 可见性) |
| **合法迁移项** | ~150（`E2001` × 112 + 级联 `E2266` × 100 + `E7301`/`E7302`/`E7304`/`E7306`/`E7403`/`E2202`） | `E2001`、`E7301` 等 | `DR-0021` 要求 `impl Send`/`Sync` 改为 `unsafe impl`（分布在 `compiler-neo/{base,syntax,hir,pool,fcu,driver,...}`，级联导致 `DenseDeclTable`/`ComptimeMemo`/`Scheduler` 字段缺失 `E2266`）；`packages/index_vec/src/primary.fl:159` `case :within_cap` 缺 `value'drop_outcomes`；`compiler-neo/body_ir/src/tests.fl:715` `quote` 需稳定绑定 `let snap = body`；`compiler-neo/{base,body_ir,fcu,pool,resolve,driver,iir/src/cgu.fl}` 若干显式 `outcomes`/借用契约更新。 | `compiler-neo/` + `packages/index_vec/` |

> 以上五项 Stage-0 / `library/` 缺陷已按协作协议以 `@coordinator [stage0-bug]` 上报，待 Stage-0 修复并刷新 `./target/release/luna` 后，立即重跑 Batch 0 完成 Stage-1 M1/M2 实测并推进 Batch 1–3。

---

## 3. 分阶段实施路线与验证闸门

所有修改须严格遵守 `flurry-programming`、`flurry-dod-programming` 与 `flurry-api-design` 规范，保持零特判、零 Stage-0 变通。

### Batch 0 — 基线实测与诊断归类（`[silver-merged]` 后立即执行）
1. 检查 `free -m`（`>= 4096 MiB`），使用 Stage-0 dev 配置构建 Stage-1：
   ```sh
   timeout 600 ./target/release/luna build compiler-neo/luna --sysroot library --cache-dir /tmp/luna-neo-fe-cache -j 4 -o /tmp/luna-neo-fe-stage1
   ```
2. 使用 `/tmp/luna-neo-fe-stage1` 以 `-j 4 --max-diagnostics 500 --format json` 依次测量：
   - M1：`hello_std.fl`（`--sysroot library`）
   - M2：`packages/{index_vec,hash_kit,source_map,soa_kit,diagnostic,llvm_kit}`
   - 专项复现：`issues/0419-*`、`issues/0422-*`、`issues/0423-*`、`issues/0424-*`
3. 将精确错误码分布、首条触发位置与根因聚类写入本文档 §2.1 实测表。

### Batch 1 — M1 零错误与核心前中端对齐（P1、P4、P5、P6、P8）
聚焦同时消除 M1 残余误差与最高杠杆通用机制缺口：
1. **P5（空携带视图 `value'reach`）**：
   - 将 `verify/src/memory_effects.fl` 中 `empty_carried` 检查提前到 `from`/`to` 源对检查之前；
   - 补齐 `verify/src/element_origins.fl` 的 `dependency_free`（支持 `error_qualified`/`deferred_error_result`，对含 `quote` 运行时参数的 `nominal` 闭环返回 `false`，直接检查 `Closure` 字面量捕获表达式）。
2. **P1（纯上下文闭包捕获 Drop 纪律）**：
   - 在 `elab/src/closures.fl` 检查 `%c pure fn` / `RawTermTag.pure_function` 目标拒绝 `needs_drop == true` 的捕获并报 `E2202`；
   - 在 `resolution/src/fields.fl` / `resources.fl` 中对签名是 `RawTermTag.pure_function` 的 `contextual_closure` 判定无析构，同时保持抽象非纯 `%c fn` 为保守可析构。
3. **P4（非 `lift` 名义 `quote` 参数域校验）**：
   - 修复 `elab/src/expr_type_app.fl:50` 的 `quoted_input`，允许非 `lift` 域并校验实参载体；
   - 确认 `elab/src/infra_binders.fl` 对局部和全局 `RuntimeGlobal` 均报 `E2202`。
4. **P6（完全具体 trait impl 契约尊重）**：
   - 在 `verify/src/{calls.fl,memory_effects.fl,oracle.fl}` 中识别完全 ground 的具体 trait impl 调用点（基于已解析的 `frozen_impl`/`mounted_named_impl` witness 与 ground 实参），采用该 impl 方法的公开接口契约而不退化为未标注 trait 声明，且绝不内联私有体摘要。
5. **P8（`==`/`!=` 双侧枚举简写与 `ComptimeEq`）**：
   - 在 `elab/src/operators.fl` 补齐左右双侧 `.variant`/`.group.variant`/`.variant(args)` 简写的上下文期望类型；
   - 在 `elab/src/expr_overloads.fl` 补齐 comptime 阶段走 `meta.ComptimeEq` 与 `ne` 回退路径。

### Batch 2 — 借用模式与静态纯度完善（P3、P7）+ M2 核心六包攻坚
1. **P3**：补齐 `elab/src/patterns.fl` 对 `*!DecideAllocErr(...) T`（`deferred_error_result`）与借用多错误通配绑定 `E2236` 的诊断，复核 `verify/src/affine_cleanup.fl`。
2. **P7**：按 DR-0016 与 DR-0021 补齐前端语法/HIR 与验证器对齐：
   - `syntax/src/parse_item.fl`、`hir`、`elab` 补齐 `static var` 解析与可变静态标记，以及负向实现（`impl !Send` / `impl !Sync`）解析与一致性校验（`unsafe impl` 已在 `elab/src/infra_impls.fl:783-785` 接通）；
   - 在 `verify/src/{graphs.fl,memory_effects.fl,purity_stack.fl}` 区分不可变 `static`、`static var`、内部可变/名义 `static` 与 volatile `static`，补齐 `E7501`/`E7305` 与 `KillAllocation` 深度界。
3. **M2 根因清零（`index_vec` → `hash_kit` → `source_map` → `diagnostic` → `llvm_kit` → `soa_kit`）**：
   - 按 Batch 0 实测聚类，优先修复高频通用前中端缺陷（例如 `soa_kit` 中的反射/宏/构造器解析、`llvm_kit` 中的 FFI/packed/指针契约、`diagnostic`/`source_map` 中的视图与闭包推导），逐包推进至 `test` 通过。

### Batch 3 — M3 工作区检查推进与回归固化
- 运行 Stage-1 `check compiler-neo --workspace --sysroot library -j 4` 测量 M3 误差收敛，将新增回归全部沉淀到对应 `compiler-neo/{elab,resolution,verify,hir,iir}/src/*tests*.fl`。

### 每个 Batch 的强制验证闸门
1. `./target/release/luna fmt --check compiler-neo` 通过（0 diff）。
2. 受影响 `compiler-neo/<pkg>` 的 Stage-0 `test`（`-j 4`，`timeout 600`）全部通过。
3. 重新用 Stage-0 构建 `/tmp/luna-neo-fe-stage1` 并运行 Stage-1 M1 + M2（`-j 4`），记录精确前后对比（错误总数、各包错误码变化）至本文档。
4. 在提交前发 `@verifier` 审阅完整 diff 与验证证据，待 `@verifier` 通过后再按协调流程落地提交。

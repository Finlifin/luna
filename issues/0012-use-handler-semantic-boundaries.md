# Issue 0012: `.use(handler)` 全维度语义边界测试与缺陷报告

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-13
- **被测基线**：`dev@8ed04491-dirty`（`tmp/adversarial/bin/luna` + `tmp/adversarial/library`）
- **权威语义依据**：
  - `docs/type/handlers.md`（§三个结果、§错误处理、§部分处理与转发）
  - `docs/algebraic-effect-and-delimited-continuation/handling-capability.md`（§Trait 与 elaboration 的分工、§环境与结果、§处理能力绑定与 `.use`）
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`（§显式栈池实例 `.use(pool)` 与 `.use(runtime)`）
  - `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md`（`.use(runtime)` 调度与栈存储接入）
  - `docs/traits/protocols.md`（§通过接口恢复错误、协议效果与资源计入摘要）
  - `docs/traits/derivation.md`（`derive Trait.use(strategy) for Type` 显式策略选择与 `requires` 前置条件）
  - `docs/style/idiomatic-code.md`（可复用零大小 `HandleError<SrcErr, !DstErr T>` 错误转换适配器）
- **专项用例规模与结果**：围绕 `.use(...)` 在 Flurry 中的**四大语法／语义位置**新增 **26 个**自校验边界用例（`--tag use-handler`，测试集总规模 `692 -> 718`，`advtest.py lint`：**0** 问题）：
  - **`11 PASS`**（已兑现的核心语义守卫）
  - **`15 XFAIL`**（暴露出 **11 项**未兑现或有 Soundness 漏洞的语义边界：`BACKEND-30..31`、`TYPES-43..49`、`FRONTEND-19`、`RESOURCES-48`）
  - 全量测试集实跑：`686 PASS / 32 XFAIL / 0 FAIL / 0 XPASS / 0 ERROR`（耗时 `49.4s`）。

---

## 一、`.use(...)` 四大语义角色的边界矩阵与暴露的 11 项缺陷

### 1.1 错误处理能力接入：`comp.use(handler)`（`builtin.HandleError<E, R>`）

| 语义边界契约（正式文档依据） | 实测状态 | 缺陷 ID / 守卫用例与根因定位 |
|---|---|---|
| **单次求值、成功跳过与 `Drop` 清理**（`protocols.md:207`、`handling-capability.md:145`）：`Ok` 路径不调 `handle_error`；无论 `Ok`/`Err`，`handler` 仅求值 1 次、析构 1 次 | **PASS** | `backend/076-use-error-ok-skips-handler-and-drops-once.fl` |
| **部分错误消去与链式 `.use(h1).use(h2)`**（`handlers.md:35-44`、`handling-capability.md:40`）：只消去匹配错误，其余错误保持身份与载荷转发 | **PASS** | `backend/077-use-error-partial-row-forward-and-chain.fl` |
| **多态错误转换适配器**（`idiomatic-code.md:27-40`）：`impl HandleError<JsonErr, !AppErr T> for Adaptor where T` 应用于 `![JsonErr, IoErr] u32` 合并为 `![AppErr, IoErr] u32` | **PASS** | `backend/078-use-error-polymorphic-adaptor-merges-row.fl` |
| **局部自定义分配器 `!DecideAllocErr(fba.ref)` OOM 恢复**：`var fba` 上 `v.push(99u64).use(AllocToAppErr {})` 拦截 `AllocErr.OutOfMemory` | **PASS** | `backend/079-use-local-custom-alloc-err-handler-recovers-oom.fl` |
| **有状态 `*self` 指针接收者与 `pure fn` P4 纯度计入**（`handling-capability.md:31`、`protocols.md:209`）：`.use(counter.ref)` 原地累加错误次数；`pure fn` 内调用修改 `static` 的 handler 被 `[E7501]` 拒绝 | **PASS** | `backend/080`、`resources/240` |
| **Comptime 阶段隔离**（`AGENTS.md` §5）：`const` 中对 `!Err` 调用 runtime `*self` `HandleError` 被 `[E2221]` 干净拒绝 | **PASS** | `comptime/210` |
| **后缀操作数左到右求值顺序**（`protocols.md:207`）：`eval_lhs_comp().use(eval_rhs_handler())` 应先求值左部 `comp`（`1`），再求值右部 `handler`（`2`），错误时调 `handle_error`（`3`）-> `123` | **XFAIL** (`BACKEND-30`) | `backend/074`：`exprs.rs:7950, 8127` 生成 `Block([Let(h_loc, handler_e)], Match(comp_e, ...))`，**先求值右部 `handler` 再求值左部 `comp`（输出 `213`）** |
| **单对象多错误能力**（`handling-capability.md:18, 145`）：同一 `UnifiedRecovery` 同时实现 `HandleError<IoErr, u32>` 与 `HandleError<ParseErr, u32>`，对 `![IoErr, ParseErr] u32` 执行 `.use(h.ref)` 应一并消去两类错误 | **XFAIL** (`TYPES-43`) | `types/158`：`exprs.rs:7913-7940` 在遍历错误行前**只查询单个 `handle_method`**，导致第二个错误 `ParseErr` 被漏判为未处理（报 `[E2202] expected u32, found !ParseErr u32`） |
| **结果类型 `R` 与主体结果 `A` 一致性校验**（`handlers.md:31`、`protocols.md:197`：“它并不让该方法能够返回任意 R”）：`!LimitErr u32` 接入 `HandleError<LimitErr, str>` 必须静态拒绝 | **XFAIL** (`TYPES-44`, Critical) | `types/159`：`exprs.rs:7976, 8072-8111` 将 `out_ty` 硬编码为主体 `ok_ty`（`u32`），未校验 `call_ty`（`str`），**`luna check` 直接 `exit 0` 放行异构返回类型** |
| **严格通过 `builtin.HandleError` 协议解析**（`handling-capability.md:24-28`）：未实现 `HandleError`、仅定义同名固有方法 `fn handle_error` 的结构体必须拒绝 | **XFAIL** (`TYPES-45`) | `types/160`：`exprs.rs:7908` 优先走 `resolve_inherent_members(..., "handle_error")` 鸭子类型放行（`exit 0`） |
| **泛型 `DeferredErrorResult` 与 `static` 自定义分配器上的 `.use(...)`**（`AGENTS.md` §5）：泛型 `!DecideAllocErr(alloc) T` 上 `.use(12345u32)` 必须拒绝；`static TINY_FBA.ref` 上 `v.push(...).use(...)` / `v.try_push(...)` + `.use(...)` 必须正常恢复 OOM | **XFAIL** (`TYPES-46` & `BACKEND-31`, Critical) | ① `types/162`：`exprs.rs:7888` 遇到 `DeferredErrorResult` **直接静默丢弃 `handler` 返回原表达式（连 `.use(12345u32)` 都 `exit 0`）**；② `types/163`：`Id<TINY_FBA2.ref> == Id<DefaultAllocator.default>` 误判为 `true` 抹掉 `AllocErr` 报 `[E2220]`；③ `backend/075`：`STATIC_FBA.ref` 作为运行时依赖 `quote` 分配器在 `try_push` + `.use(...)` 时触发 **`SIGSEGV`（`exit 139`）** |

### 1.2 处理能力绑定模式与同步栈池接入：`let h handles ...` 与 `(expr).use(pool)`

| 语义边界契约（正式文档依据） | 实测状态 | 缺陷 ID / 守卫用例与根因定位 |
|---|---|---|
| **能力注解绑定 `let handler handles LimitErr = ...`**（`docs/grammar/syntax:173`、`handling-capability.md:12, 28, 107`、`protocols.md:191`）：正例绑定后接入 `.use(handler)`，反例绑定无该能力的对象静态拒绝 | **XFAIL** (`FRONTEND-19`) | `frontend/060, 061`：解析器尚未在 `let` 模式位接通 `handles`，直接报语法错误 `[E2002] unexpected handles here` |
| **显式同步栈池 `(work()# { pause(k) => { resume; } }).use(pool.ref)`**（`effect-abi.md:50, 111-126`、`stack_pool.fl:15`）：同步限定 continuation 独立接入 `BoundedStackPool` 而不依赖异步 runtime | **XFAIL** (`TYPES-47`) | `types/164`：`elaborate_handler_application_expr` 未接入 `std.runtime.StackPool` 协议，报 `[E2220] .use(...) requires an error-qualified expression` |

### 1.3 异步运行时接入：`(comp).use(runtime)`（`builtin.AsyncRuntime`）

| 语义边界契约（正式文档依据） | 实测状态 | 缺陷 ID / 守卫用例与根因定位 |
|---|---|---|
| **只消去 `#AsyncRuntimeOps`，保留未处理用户效应检查**（`handling-capability.md:40`）：无效应外层函数中 `(need_secret()).use(rt.ref)` 未处理 `#secret_ask` 必须报 `[E2243]` | **PASS** | `types/168-use-async-runtime-unhandled-user-effect-erasure-reject.fl` |
| **跨 `(do { consume(ticket); }).use(rt.ref)` 的外层仿射移动追踪**：内部消费 `ticket` 后外层再次访问字段必须报 `[E7401]` | **PASS** | `resources/241-use-async-runtime-affine-capture-uam-reject.fl` |
| **严格通过 `builtin.AsyncRuntime` 协议解析**：未实现 `builtin.AsyncRuntime`、仅定义固有 `fn run_async` 的 `FakeRuntime` 必须拒绝 | **XFAIL** (`TYPES-45`) | `types/161`：`exprs.rs:7839` 优先查固有 `"run_async"` 鸭子类型放行（`exit 0`） |
| **禁止可多次调用的 `%c fn()` thunk 重复消费外层仿射 `Drop` 捕获**（`once-clone-copy.md`）：`AsyncRuntime.run_async` 接收普通多态闭包 `%c fn()`，`TwiceRuntime` 调用两次 `body()` 会导致外层移入的 `Ticket` 双重析构 | **XFAIL** (`RESOURCES-48`, Critical) | `resources/239`：`elaborate_as_async_thunk`（`exprs.rs:5450-5555`）合成普通 `Closure` 时未阻止非 `Copy` 仿射捕获被多次调用（`exit 0`） |

### 1.4 显式派生策略选择：`derive Trait.use(strategy) for Type`

| 语义边界契约（正式文档依据） | 实测状态 | 缺陷 ID / 守卫用例与根因定位 |
|---|---|---|
| **未定义策略名静态拒绝** & **合法参数化／带 `requires true` 显式策略展开**（`derivation.md:35-46, 72-96`） | **PASS** | `types/169`（`[E4005]`）、`types/170`（`FormatLabel<.json>.use(json_label)` + `EnabledFlag.use(enabled_only(true))` 双引擎通过） |
| **拒绝非 `derive fn` 的普通函数与目标接口／接口实参不匹配的策略**（`derivation.md:55`：“检查它是否适用于指定完整接口与主体；失败直接诊断”） | **XFAIL** (`TYPES-48`) | `types/165, 166`：`sigs.rs:4373-4564` 在显式 `derive_strategy_opt` 分支跳过了 `DeclKind::CodeGenerator` 与目标 `trait_decl`/`derive_trait_args` 校验，`derive CustomTag.use(not_a_deriver)` 与 `derive FormatLabel<.xml>.use(json_label)` 均静默 `exit 0` |
| **策略构造期强制检查 `where requires` 子句**（`derivation.md:35-49`：“`enabled_only(false)` 在构造阶段拒绝，不能发布生成实现”） | **XFAIL** (`TYPES-49`) | `types/167`：`derive EnabledFlag.use(enabled_only(false)) for Disabled;` 静默通过 `luna check`（`exit 0`） |

---

## 二、快速复验命令

```bash
# 单独运行全部 26 个 `.use(...)` 语义边界用例（约 1.6s）
python3 tmp/adversarial/advtest.py run -j 2 --tag use-handler -v
```

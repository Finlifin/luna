# 29. 定界延续与协作式异步控制流

**语言：** [English](../../../tutorial/29-delimited-continuations-and-structured-async.md) · 简体中文

直接处理器在分支返回后总是立即回到请求点。但在生成器、协作式调度器、可提前中止的流水线以及结构化异步任务中，处理器需要更强的控制权：将计算暂停到指定的边界，决定何时以及是否恢复它，或者在干净执行全部待清理 `Drop` 的前提下直接放弃剩余计算。

Flurry 通过**单次定界延续（single-shot delimited continuation，`builtin.Continuation`）**提供这类控制能力，并在同一套协议上直接构建**结构化 `async effect`**，使异步工作可以自由组合，无需把普通辅助函数分裂成同步与异步两套方言。

## 捕获定界延续

只有当效应操作的声明包含类型为 `builtin.Continuation` 的 `catch` 参数时，才允许处理器捕获延续。在请求点（`op(args)#`）处，调用方只传普通参数；在处理器分支中，延续出现在对应位置上作为普通模式变量或 `_` 绑定，**不要**重复书写 `catch` 关键字：

```flurry
use std.prelude.*;

effect yield_num(value: u32, catch k: builtin.Continuation);

struct ProducerGuard {
    tag: str,
}

impl Drop for ProducerGuard {
    fn drop(*self) {
        println("drop: {}", self.tag.*);
    }
}

fn produce_three() -> #[yield_num] void {
    let guard = ProducerGuard { tag: "producer" }
    let _ = guard;
    for n in 0u32..3u32 {
        yield_num(n)#;
    }
}

test yield_all_values {
    -- `pool` 是实现了 `std.runtime.StackPool` 的显式栈池实例。
    var sum = 0u32;
    let acc = sum.ref;
    (produce_three()# {
        yield_num(value, k) => {
            acc.* += value;
            resume;
        },
    }).use(pool);

    assumes sum == 3u32;
}
```

捕获型处理器受四条规则约束：

1. **显式栈存储（`.use(pool)`）**：同步捕获延续需要通过 `.use(pool)` 安装显式栈池（实现 `std.runtime.StackPool` 的实例，如 `GuardedStackPool` 或 `BoundedStackPool`）。
2. **单次仿射所有权**：`builtin.Continuation` 满足 `Once`，既不实现 `Copy` 也不实现 `Clone`。每次挂起都会生成一份全新的延续，代表从请求点到该处理器提示边界（prompt）的剩余计算；消费该延续至多将控制权切回一次。
3. **三类独立结果类型（`Y`、`A`、`B`）**：`Y` 是恢复时交付给请求点的操作返回类型（上例为 `void`，因此 `resume;` 不带值），`A` 是被处理主体的正常完成类型，`B` 是整个处理器表达式的最终结果类型。捕获分支必须产出 `B`（或执行尾恢复）。
4. **深层处理器（deep handler）语义**：恢复延续时，系统会自动重新安装原本位于被捕获区段**内部**的全部处理器，而**外层**效应入口则从当前恢复点重新供应。

## 尾恢复、非尾恢复与延续逃逸

在捕获分支内部，Flurry 区分两种恢复方式：

| 恢复形态 | 写法 | 栈帧与清理行为 |
|---|---|---|
| **尾恢复（tail resumption）** | `resume expr;` 或 `resume;` | 切入 `k` **之前**先清理处理器分支自身的局部变量；反复 `yield` 零栈帧累积 |
| **非尾恢复（non-tail resumption）** | 用 `std.runtime.TypedContinuation<Y, B>` 封装 `k` 后调用 `k.resume_with(val)` | 保留当前调用帧，使恢复后的后续代码能够检查或变换整体结果 `B` |

Flurry 并不禁止延续逃逸出处理器分支（例如将 `k` 移入调度器的等待队列）。相反，可达性检查器会静态验证底层栈池、处理器环境以及所有借用目标都拥有足够长的存活期。已挂起的延续始终必须在挂起它的**同一个 OS 线程**上恢复，而已分配的栈段也必须归还给它最初所属的**来源栈池（origin pool）**。

两条静态错误规则保障延续的健全性：

```flurry
-- 编译期错误 1：对同一个单次延续消费两次。
fn double_resume_rejected(k: std.runtime.TypedContinuation<u32, u32>) -> u32 {
    let a = k.resume_with(1u32);
    let b = k.resume_with(2u32); -- `k` 已被移动消费。
    a + b
}
```

此外，跨越捕获型效应请求保持未消费的 `Linear`（必须显式消费、不实现 `Drop`）资源存活会在编译期被静态拒绝（`E7409`），因为被放弃的延续无法自动替用户执行任意线性消费逻辑。

## 放弃清理与 C 帧屏障

如果捕获分支直接返回类型 `B` 的值而不恢复或转移 `k`——或者用 `_` 匹配延续——离开分支时会丢弃 `k` 并触发**放弃协议（abandonment protocol）**：

```flurry
test abandon_after_first {
    var first_seen = 0u32;
    let slot = first_seen.ref;
    (produce_three()# {
        yield_num(value, _) => {
            slot.* = value + 10u32;
            -- 延续在此被丢弃：`ProducerGuard.drop` 依然会执行。
        },
    }).use(pool);

    assumes first_seen == 10u32;
}
```

放弃协议沿着一条**隐藏内部中止通道**重新进入已挂起的执行栈，按初始化逆序对被捕获区段内所有存活局部变量执行 `Drop`，随后再将栈段归还来源栈池。这条隐藏中止通道**不属于**用户错误行，既不能被 `! { ... }` 拦截，也不会触发 `catch`。

若被捕获区段跨越了外部 C ABI 栈帧，跨越该 C 帧执行挂起并随后**恢复**是被允许的，但跨越 C 帧执行**放弃**则被严格禁止（能静态排除的在编译期拒绝，其余路径由确定性 trap 屏障兜底）。

## 无函数染色的结构化异步效应

`async effect` 将**提交**并发工作与**等待**结果完成解耦。发起 `async effect` 会立即在运行时提供的栈上注册一个结构化子任务并返回实现 `builtin.Await` 的 `Future`；后缀 `.await` 仅在结果尚未就绪时通过运行时的效应协议协作式挂起。

普通辅助函数无需添加 `async` 关键字或区分函数“颜色”即可参与异步计算——只需在返回类型的效应行中列出它所请求的效应：

```flurry
enum FetchErr {
    TimedOut,
}

async effect fetch_shard(id: u32) -> !FetchErr u32;

fn sum_two_shards() -> #[fetch_shard] !FetchErr u32 {
    let left = fetch_shard(1u32)#;
    let right = fetch_shard(2u32)#;
    let a = left.await!;
    let b = right.await!;
    a + b
}

test structured_async_scope {
    -- `runtime` 实现 `builtin.AsyncRuntime`（封装调度器与栈池）。
    let outcome = (sum_two_shards()# {
        async fetch_shard(id) => {
            if id == 1u32 { 20u32 } else { 22u32 }
        },
    }).use(runtime);

    let total = outcome! {
        .TimedOut => 0u32,
    }
    assumes total == 42u32;
}
```

每一处包含 `async` 分支的处理器安装都构成一个**结构化并发作用域（structured concurrency scope）**，拥有其分支派生的全部子任务：

| 作用域退出路径 | 对所属子任务的行为 |
|---|---|
| 主体正常完成（即使丢弃了未 `.await` 的 `Future`） | 作用域等待全部剩余子任务完成并清理完毕后，再销毁处理器资源 |
| 提前退出（`!`、`return`、`break`、`continue` 或外层取消） | 作用域向所有存活子任务发出协作式取消信号，等待各自 `Drop` 清理完毕后再释放处理器环境 |
| 子任务返回 `!E Y` | 由 `future.await` 作为普通 `!E Y` 值交付；错误结果与任务取消保持正交 |

注意：丢弃一个尚未 `.await` 的 `Future` **不会**让子任务变成孤儿，也不会静默取消它；生命周期所有权始终归外围处理器作用域管理。为 `async effect` 编写处理分支时若省略 `async` 会报静态类别不匹配错误，对承载 `Once` 移动值的 `Future` 重复 `.await` 同样会被拒绝。

## 通过替换处理器实现确定性仿真测试

由于时钟、外部 RPC 与异步 I/O 全部声明为效应而非硬编码操作系统调用，同一份核心业务逻辑在生产环境可直接运行在真实宿主设施上，在测试中则可接入单线程确定性仿真处理器：

```flurry
use std.time.{Clock, Duration, Instant, SystemTime, with_system_clock}

enum RpcErr {
    Unavailable,
}

effect rpc_ping(node: u32) -> !RpcErr bool;

fn probe_with_backoff(node: u32) -> #[Clock, rpc_ping] bool {
    let first = rpc_ping(node)#! {
        .Unavailable => false,
    }
    if first {
        return true;
    }
    Clock.sleep(Duration.from_millis(250u64))#;
    rpc_ping(node)#! {
        .Unavailable => false,
    }
}

test simulate_retry_without_real_sleep {
    var attempts = 0u32;
    var slept_ms = 0u128;
    let tries = attempts.ref;
    let slept = slept_ms.ref;

    let ok = (probe_with_backoff(7u32)# {
        rpc_ping(_node) => {
            tries.* += 1u32;
            if tries.* == 1u32 { error RpcErr.Unavailable } else { true }
        },
    })# {
        Clock.now() => Instant.now(),
        Clock.system_now() => SystemTime.UNIX_EPOCH,
        Clock.sleep(dur) => {
            slept.* += dur.as_millis();
        },
    }

    -- 零真实墙上时间等待，瞬间且确定地完成重试验证。
    assumes ok and attempts == 2u32 and slept_ms == 250u128;
}
```

在生产环境中，只需把同一调用套在 `with_system_clock` 与真实网络处理器中，即可对接操作系统定时器与套接字，无需修改 `probe_with_backoff` 的任何一行代码。

## 本章要点

- 通过 `catch k: builtin.Continuation` 声明可捕获延续的效应操作，在处理器分支中用普通模式匹配 `k`（或 `_`），并用 `.use(pool)` 安装显式栈池。
- 迭代式控制流优先使用尾恢复 `resume expr;` / `resume;` 以保持常数栈深；需要在恢复后继续处理整体结果 `B` 时，使用 `TypedContinuation.resume_with`。
- 丢弃未恢复的延续会沿隐藏内部中止通道触发确定性 `Drop` 清理，确保被挂起栈帧上的所有存活资源正确析构。
- `async effect`、`async` 处理分支与 `.use(runtime)` 提供立即派生的子任务、`.await` 挂起以及结构化排空与取消，同时不分裂普通函数的调用颜色。
- 将时间与 I/O 建模为效应后，无需改动领域代码即可在真实宿主设施与确定性仿真处理器之间自由切换。

---

**导航：** [← 28. 零开销效应：Direct Passing 与 inline effect](28-zero-overhead-effects-direct-passing-and-inline.md) · [教程目录](README.md) · [30. 渐进契约与 verified 形式化验证 →](30-progressive-contracts-and-verified-code.md)

**延伸阅读：** [限定 continuation 与单次恢复](../docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md) · [异步代数效应与结构化并发](../docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) · [效应 ABI 与栈池协议](../docs/algebraic-effect-and-delimited-continuation/effect-abi.md) · [`std.runtime` 模块概览](../../../library/std/runtime/README.md)

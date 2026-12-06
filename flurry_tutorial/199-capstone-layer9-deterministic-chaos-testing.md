# Flurry 演进手记 (199)：综合实战第九层（全链路仿真验收）：用 `template test` 与虚拟效应 Handler 跑通确定性故障注入

欢迎来到 **Orion 异构流式信号处理与遥测引擎** 综合实战的最后一层——**Layer 9（全链路确定性混沌测试与验收层）**。

在前面的八篇手记（第 191～198 篇）中，我们自底向上搭建了完整的八层引擎架构：
- **Layer 1 ～ 3**：零拷贝跨元素 `BitVec` 协议帧解码、`&reachability` 分片环形队列、`verified fn` 与 `outcomes` 读写分离证明；
- **Layer 4 ～ 5**：2LTT + CMTT 单孔链式展开 FIR 卷积核、`^attrs.compilation.intrinsic_enum` 硬件 FMA 与 `^cuda.global` 管线投射；
- **Layer 6 ～ 8**：代数效应与前后置 `catch` 容错流水线、`atomic` STM 指标汇总、以及 `derive fn` + `dyn Trait` 声明式插件外壳。

现在，我们要对整套 Orion 引擎执行最严苛的工业级全链路验收：
**独立于真实的物理射电望远镜、不启动真实的睡眠定时器、不发往真实的网络套接字，而是在纯内存的确定性沙箱中，向流水线精确注入“GPU 瞬态忙”、“紧急信标脉冲”与“重负载并发汇总”，并验证每一个生命周期钩子、每一次故障降级、每一条告警计数都 100% 符合数学预期。**

```
+=============================================================================+
|       Orion Signal Engine —— Layer 9: template test 与虚拟效应混沌沙箱        |
+=============================================================================+
| template test with_orion_chaos_sandbox                                      |
|   where body: < env: *OrionTestEnv |- void >                            |
|   +-- 1. 夹具初始化: 创建干净的 OrionTelemetryBoard 与 VirtualClock           |
|   +-- 2. 挂载虚拟效应 Handler: 拦截 current_node_id / yield_pipeline_tick /  |
|   |      record_fault_metric / emit_urgent_alert                            |
|   +-- 3. 内联拼接 ~<body>: 执行具体的正常/混沌测试用例                        |
|   +-- 4. 作用域退出: 自动触发 Drop 审计并断言事务与资源零泄漏                  |
+=============================================================================+
```

今天，我们就用第 078 篇与 `docs/functions/templates.md` 确立的 **`template test` 上下文模态测试夹具（Contextual Test Templates）** 配合 **虚拟代数效应处理器（Virtual Effect Handlers）**，完成 Orion 引擎的完整合拢。

---

## 一、 问题背景：为什么传统的 `beforeEach / afterEach` 钩子无法胜任系统级混沌测试？

在传统测试框架中，测试夹具（Test Fixture）通常靠 `setUp()` 和 `tearDown()` 两个割裂的回调函数，把共享状态塞进全局变量或测试类的成员变量里。这种模式在系统级测试中有三大问题背景：
1. **无法包裹控制流与效应处理器（Cannot Wrap Handlers）**：代数效应处理器 `(~<body>)# { ... }` 或局部资源作用域必须像洋葱一样**从外向内包裹**整个测试主体。用割裂的 `beforeEach` 根本无法在 `beforeEach` 里打开一个效应处理作用域、等到 `afterEach` 再去关闭它。
2. **可达性与栈资源无法安全传递**：如果夹具初始化了一块带局部可达性约束的分片环形缓冲区，全局变量根本无法合法持有它的局部借用；
3. **卫生性失控（Hygiene Leakage）**：如果用传统的无类型宏去拼接测试代码，测试用例很容易偶有疏忽读写到夹具内部用来计数的私有审计变量，导致测试自欺欺人地“假通过”。

---

## 二、 第一步：用 `template test` 结合 CMTT 上下文 `< Γ |- ... >` 构建洋葱夹具

在 Flurry（见 `docs/functions/templates.md`）中，`template test` 是 CMTT（上下文模态类型论）在工程测试领域的杀手级应用：
- 模板通过 `where body: < env: *OrionTestEnv |- #[current_node_id, record_fault_metric, yield_pipeline_tick, emit_urgent_alert] void >` 明确声明：**测试主体 `body` 是一段只能看见上下文变量 `env`、并可触发沙箱所接管效应的模态代码盒**；
- 在模板函数体内部，我们可以先在栈上创建受 RAII（`Drop`）守卫的审计追踪器与 `OrionTestEnv`，再开启 `(~<body>)# { ... }` 虚拟效应沙箱，把 `~<body>` 直接拼接在洋葱的最中心。
- 每一个 `test ... use with_orion_chaos_sandbox` 都会在编译期独立实例化出一份完整的测试入口函数，彼此之间**100% 物理隔离**。

```text
+-----------------------------------------------------------------------------+
|            template test 的 CMTT 洋葱包裹结构与严格卫生边界                   |
+-----------------------------------------------------------------------------+
|  template test with_orion_chaos_sandbox                                     |
|  +-----------------------------------------------------------------------+  |
|  | let internal_canary: u64 = 0xDEADBEEF; -- 模板私有变量 (对 body 不可见) |  |
|  | var sandbox_env = OrionTestEnv { ... }; -- 显式暴露给上下文 < env >    |  |
|  |                                                                       |  |
|  | (~<body>)# {                                                          |  |
|  |     {- 拦截虚拟时钟、节点 ID、故障遥测与紧急告警效应 -}                 |  |
|  | }                                                                     |  |
|  | assumes internal_canary == 0xDEADBEEF; -- 模板尾部统一不变量审计        |  |
|  +-----------------------------------------------------------------------+  |
+-----------------------------------------------------------------------------+
```

来看完整的 `Layer 9` 测试夹具定义：

```flurry
-- 复用前面各层的核心效应与状态定义
^attrs.effects.direct_passing
effect current_node_id() -> u32;

effect record_fault_metric(node_id: u32, fault_code: u32) -> void;
effect yield_pipeline_tick() -> void;
effect emit_urgent_alert(channel: u8, peak_energy_milli: u64) -> void;

struct OrionTestEnv {
    virtual_ticks: u64,
    recorded_faults: u64,
    last_fault_node: u32,
    urgent_alerts_fired: u64,
}

-- 定义全链路混沌测试模板：只向测试主体暴露 `env: *OrionTestEnv` 与虚拟沙箱效应行
template test with_orion_chaos_sandbox
where
    body: < env: *OrionTestEnv |- #[current_node_id, record_fault_metric, yield_pipeline_tick, emit_urgent_alert] void >,
{
    -- 模板私有审计变量：测试主体 ~<body> 完全无法看见或篡改它。
    let internal_canary: u64 = 0xDEADBEEF;

    var sandbox_env = OrionTestEnv {
        virtual_ticks: 0,
        recorded_faults: 0,
        last_fault_node: 0,
        urgent_alerts_fired: 0,
    }
    let env: *OrionTestEnv = sandbox_env.ref;

    -- 挂载确定性虚拟效应处理器，包裹测试主体 ~<body>
    (~<body>)# {
        current_node_id() => 42,
        record_fault_metric(nid, _code) => {
            if env.recorded_faults.* < 1000000 {
                env.recorded_faults.* += 1;
            }
            env.last_fault_node.* = nid;
        },
        yield_pipeline_tick() => {
            -- 虚拟时钟推进 1 个确定性滴答，零真实睡眠等待。
            if env.virtual_ticks.* < 1000000 {
                env.virtual_ticks.* += 1;
            }
        },
        emit_urgent_alert(_ch, _peak) => {
            if env.urgent_alerts_fired.* < 1000000 {
                env.urgent_alerts_fired.* += 1;
            }
        },
    }

    -- 模板收尾统一不变量检查：确认金丝雀未被破坏
    assumes internal_canary == 0xDEADBEEF;
}
```

---

## 三、 实战第二步：确定性虚拟效应重放与 `test ... use` 模板实例化

先来看可以直接在 `luna test` 中跑通的纯内存确定性虚拟效应重放测试（零真实睡眠、零外部 I/O，同时保持效应处理器与调用方之间的无别名分离）：

```flurry
^attrs.effects.direct_passing
effect current_node_id() -> u32;
effect record_fault_metric(node_id: u32, fault_code: u32) -> void;
effect yield_pipeline_tick() -> void;
effect emit_urgent_alert(channel: u8, peak_energy_milli: u64) -> void;

-- 模拟单次全链路批次执行（串联 Layer 1 解码 -> Layer 4/5 滤波 -> Layer 6 容错 -> Layer 7 汇总）
fn run_simulated_orion_batch(
    raw_energy: u64,
    inject_gpu_busy: bool,
) -> #[current_node_id, record_fault_metric, yield_pipeline_tick, emit_urgent_alert] u64 {
    let nid = current_node_id()#;

    if inject_gpu_busy {
        -- 触发 Layer 6 的前置 catch 遥测记录与异步退避重试
        record_fault_metric(nid, 101)#;
        yield_pipeline_tick()#;
    }

    if raw_energy >= 10000 {
        emit_urgent_alert(1, raw_energy)#;
    }
    raw_energy
}

-- ✅ 可直接运行的确定性混沌重放测试（GPU 瞬态忙 + 紧急能量脉冲）
test direct_virtual_chaos_replay {
    var ticks: u64 = 0;
    var faults: u64 = 0;
    var last_node: u32 = 0;
    var alerts: u64 = 0;

    let e1 = run_simulated_orion_batch(4000, true)# {
        current_node_id() => 42u32,
        record_fault_metric(nid, _code) => {
            if faults < 1000000 { faults += 1; }
            last_node = nid;
        },
        yield_pipeline_tick() => {
            if ticks < 1000000 { ticks += 1; }
        },
        emit_urgent_alert(_ch, _peak) => {
            if alerts < 1000000 { alerts += 1; }
        },
    }
    let e2 = run_simulated_orion_batch(12000, false)# {
        current_node_id() => 42u32,
        record_fault_metric(nid, _code) => {
            if faults < 1000000 { faults += 1; }
            last_node = nid;
        },
        yield_pipeline_tick() => {
            if ticks < 1000000 { ticks += 1; }
        },
        emit_urgent_alert(_ch, _peak) => {
            if alerts < 1000000 { alerts += 1; }
        },
    }

    assumes e1 == 4000;
    assumes e2 == 12000;
    assumes ticks == 1;
    assumes faults == 1;
    assumes last_node == 42;
    assumes alerts == 1;
}
```

配合 `with_orion_chaos_sandbox` 测试模板，我们可以把重复的虚拟效应处理器抽离进夹具，一次定义、多点复用，分别实例化黄金路径测试与混沌故障注入测试：

```flurry
^attrs.effects.direct_passing
effect current_node_id() -> u32;
effect record_fault_metric(node_id: u32, fault_code: u32) -> void;
effect yield_pipeline_tick() -> void;
effect emit_urgent_alert(channel: u8, peak_energy_milli: u64) -> void;

struct OrionTestEnv {
    virtual_ticks: u64,
    recorded_faults: u64,
    last_fault_node: u32,
    urgent_alerts_fired: u64,
}

template test with_orion_chaos_sandbox
where
    body: < env: *OrionTestEnv |- #[current_node_id, record_fault_metric, yield_pipeline_tick, emit_urgent_alert] void >,
{
    let internal_canary: u64 = 0xDEADBEEF;
    var sandbox_env = OrionTestEnv {
        virtual_ticks: 0,
        recorded_faults: 0,
        last_fault_node: 0,
        urgent_alerts_fired: 0,
    }
    let env: *OrionTestEnv = sandbox_env.ref;

    (~<body>)# {
        current_node_id() => 42,
        record_fault_metric(nid, _code) => {
            if env.recorded_faults.* < 1000000 { env.recorded_faults.* += 1; }
            env.last_fault_node.* = nid;
        },
        yield_pipeline_tick() => {
            if env.virtual_ticks.* < 1000000 { env.virtual_ticks.* += 1; }
        },
        emit_urgent_alert(_ch, _peak) => {
            if env.urgent_alerts_fired.* < 1000000 { env.urgent_alerts_fired.* += 1; }
        },
    }
    assumes internal_canary == 0xDEADBEEF;
}

fn run_simulated_orion_batch(
    raw_energy: u64,
    inject_gpu_busy: bool,
) -> #[current_node_id, record_fault_metric, yield_pipeline_tick, emit_urgent_alert] u64 {
    let nid = current_node_id()#;
    if inject_gpu_busy {
        record_fault_metric(nid, 101)#;
        yield_pipeline_tick()#;
    }
    if raw_energy >= 10000 {
        emit_urgent_alert(1, raw_energy)#;
    }
    raw_energy
}

-- ✅ 测试实例 1：正常黄金路径验收
test normal_telemetry_flow use with_orion_chaos_sandbox {
    let e1 = run_simulated_orion_batch(2500, false)#;
    let e2 = run_simulated_orion_batch(3500, false)#;

    assumes e1 == 2500;
    assumes e2 == 3500;
    assumes env.virtual_ticks.* == 0;
    assumes env.recorded_faults.* == 0;
    assumes env.urgent_alerts_fired.* == 0;
}

-- ✅ 测试实例 2：确定性混沌注入（GPU 瞬态忙 + 紧急能量脉冲）
test chaos_gpu_busy_and_urgent_beacon use with_orion_chaos_sandbox {
    -- 第一批：注入 GPU 瞬态繁忙故障
    let e1 = run_simulated_orion_batch(4000, true)#;
    -- 第二批：注入 12000 毫焦耳高能脉冲，触发紧急告警
    let e2 = run_simulated_orion_batch(12000, false)#;

    assumes e1 == 4000;
    assumes e2 == 12000;
    -- 验证虚拟时钟恰好推进了 1 tick，且节点 42 的故障被精确捕获
    assumes env.virtual_ticks.* == 1;
    assumes env.recorded_faults.* == 1;
    assumes env.last_fault_node.* == 42;
    assumes env.urgent_alerts_fired.* == 1;
}
```

注意这两个测试用例运行时的美妙特性：
- 它们无需等待哪怕 1 毫秒的真实操作系统定时器（`virtual_ticks` 纯内存自增）；
- `normal_telemetry_flow` 和 `chaos_gpu_busy_and_urgent_beacon` 各自拥有完全独立的 `sandbox_env` 栈实例，哪怕并行跑一万次也不会互相污染状态。

---

## 四、 编译器如何拦截测试主体访问模板私有变量？（负向示例）

如果某个编写测试用例的程序员知道 `with_orion_chaos_sandbox` 模板内部有一个局部变量 `internal_canary`，试图在 `test ... use` 的代码块里直接读取或修改 `internal_canary`，会发生什么？

因为 `where body: < env: *OrionTestEnv |- ... >` 只向 `body` 的上下文暴露了 `env`，`internal_canary` 不在上下文契约中，CMTT 类型检查器会在编译期直接报错 `[E4005] cannot find 'internal_canary' in this scope`：

```flurry
^attrs.effects.direct_passing
effect current_node_id() -> u32;

struct OrionTestEnv {
    virtual_ticks: u64,
}

template test with_orion_chaos_sandbox
where
    body: < env: *OrionTestEnv |- void >,
{
    let internal_canary: u64 = 0xDEADBEEF;
    var sandbox_env = OrionTestEnv { virtual_ticks: 0 }
    let env: *OrionTestEnv = sandbox_env.ref;
    (~<body>)# {
        current_node_id() => 42,
    }
    assumes internal_canary == 0xDEADBEEF;
}

-- ❌ 负例：测试主体企图访问未在模板上下文 `< env: ... >` 中暴露的模板私有变量
test hygiene_breach_attempt use with_orion_chaos_sandbox {
    -- 编译错误：[E4005] cannot find `internal_canary` in this scope
    assumes internal_canary == 0xDEADBEEF;
}
```

---

## 五、 Orion 九层实战圆满收官与大结局预告

至此，我们已经亲手用 Flurry 从零构建并验收了整座 **Orion 异构流式信号处理与遥测引擎**：
- 从 **Layer 1** 的单个比特（`BitVec` 跨元素模式），
- 到 **Layer 2 & 3** 的每一个字节槽位与指针代际（`&reachability` + `verified fn` + `outcomes`），
- 到 **Layer 4 & 5** 的编译期展开语法树与 GPU 硅片指令（2LTT + CMTT + `^cuda.global` + `'intrinsic`），
- 到 **Layer 6 & 7** 的并发协程控制流与乐观事务状态（`#Effect` + `!Err` + `atomic` STM），
- 再到 **Layer 8 & 9** 的声明式工程外壳与确定性混沌仿真（`derive fn` + `dyn Trait` + `template test`）。

下一篇——**第 200 篇**，将是整部《Flurry 演进手记》的大结局。让我们站在山巅回望这 200 篇波澜壮阔的旅程，看 **正确性（Correctness）、性能（Performance）与抽象力（Abstraction）** 是如何在类型论的星空下合而为一的。

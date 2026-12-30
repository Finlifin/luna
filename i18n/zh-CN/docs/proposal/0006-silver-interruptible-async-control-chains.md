# Proposal 0006: Silver GUI 灵活异步控制链设计（可中断动画、手势切换与零样板交互）

**语言：** [English](../../../../docs/proposal/0006-silver-interruptible-async-control-chains.md) · 简体中文

- **状态**：Implemented（Core Control Chains, Retained Diff Patch, Instanced SDF Batcher & 10K Pooled Widgets Verified）
- **日期**：2026-12-13
- **关联正式文档**：
  - [异步代数效应](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)
  - [效应 ABI 与调用约定](../algebraic-effect-and-delimited-continuation/effect-abi.md)
  - [Drop 详化与资源析构](../resource-management/drop-elaboration.md)
- **关联提案**：
  - [Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射](0004-zero-tls-effect-abi-and-osdc-unwinding.md)
  - [Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构](0005-cooperative-async-control-chain-and-1m-concurrency.md)
- **关联设计稿**：`337af202:tmp/silver-design/{00-overview,01-stack-instance-and-event-loop,02-dsl-and-reactivity-bridge,03-async-and-scheduling}.md`

---

## 1. 核心定位：把 GUI 交互升级为一等可组合、可中断的控制链

在以回调驱动和显式控制器对象为主流的声明式 GUI 架构（例如 React、Flutter、SwiftUI 或 GPUI 等常见范式）中，表达**连续交互、多阶段手势与实时打断语义**通常会面临三类结构性工程开销：

- **显式状态机拆解**：开发者必须把一条连贯的交互过程拆散为庞大的枚举状态机（如 `Idle`、`Pressing`、`Dragging`、`Flinging`、`Cancelling`），并将跨事件存活的局部变量提升至外置对象字段中手工同步；
- **动画生命周期手工编排**：启动物理或补间动画往往需要持有显式控制器或帧订阅句柄（如 `AnimationController` / `Ticker`），在新事件抵达时手动调用停止接口、手工捕获并交接当前瞬时速度，并在组件退出时逐一注销订阅以防止 VSync 回调泄漏；
- **异步数据与 UI 生命周期解耦易生竞态**：当防抖搜索、弹窗确认或拖拽预览等异步网络请求与 UI 事件交织时，往往需要在各处穿插取消令牌（`CancellationToken` / `AbortController`）与存活标志位（`mounted`）检查；一旦某个分支遗漏检查，便可能出现**过期响应覆盖最新状态**或**组件卸载后的悬垂回调**。

Silver GUI 的核心设计是将 **“组件栈实例（`pull_event`）+ 帧时钟（`next_vsync`）+ 异步效应（`async effect`）+ 结构化竞速取消（`await_first` / OSDCU）”** 统一为一条零样板、直线可读的一等控制链：

- **动画即普通 `while` 循环异步任务**：每一帧推进物理状态只需在循环体中等待 `next_vsync()`，无需外部控制器对象；
- **打断异步动画即一次 `await_first` 竞速胜出或作用域退出**：由 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 的 OSDCU 在 ~10 ns 量级内安全取消旧动画任务、确定性运行 `Drop` 注销 VSync 订阅，并将当前位置与瞬时速度无缝交接给下一段动画；
- **整棵组件树、动画树与网络请求树共享同一棵结构化 Task 树**：卸载父面板时，调度器自动级联取消其下所有在飞动画与后台网络请求；同时依托 `bounded_stack_bytes` 与 OSDCU（`Drop` 跑在驱动栈 `S0` 不占协程栈），单个组件栈实例可稳定驻留于 **256B–512B `BoundedStackPool`** 槽位中。

---

## 2. 统一 GUI 控制链原语

Silver GUI 将输入事件流、VSync 帧时钟与异步后台工作统一纳入 `async effect` 与协作竞速模型，与 `packages/async_rt`、`packages/uring_rt` 共用同一套底层控制链与 `TaskArena` 协议：

```flurry
-- 帧时钟与组件事件效应（均挂起在组件自身的有界栈上，0 堆分配 WaitNode）
pub effect enum SilverLoopOps {
    async next_vsync() -> FrameTick,      -- 等待下一帧 VSync（携带 dt_secs 与预测呈现时间）
    async next_event() -> WidgetEvent,    -- 等待发往本组件的下一条交互事件
}

-- 动画通道：一个普通的异步效应，在子任务中持续推进物理状态
pub async effect run_spring(
    target: f32,
    stiffness: f32,
    damping: f32,
);
```

### 2.1 零染色与确定性虚拟时钟热插拔

- **函数零染色**：组件函数无需引入额外的语法类别，仅在返回效应行中声明所需能力（例如 `#[SilverLoopOps, render_dirty]`、`#theme_ctx`、`#locale_ctx`）；
- **确定性单元测试与桌面运行时双驱动**：在自动化测试中，可为 `#SilverLoopOps` 注入确定性虚拟帧时钟 `SilverLoopDriver`，按精确毫秒步长逐帧推进并断言任意帧的弹簧坐标、速度交接点与取消瞬间的 `Drop` 计数；在桌面端运行时，则直接无缝切换为真实 VSync 合成器节拍，组件源码零修改。

---

## 3. 四大标志性灵活控制链范式

### 3.1 范式 1：实时打断异步弹簧动画并无缝交接速度（Interruptible Spring Handoff）

当卡片正在滑向展开态（例如进度 40%、仍带有向右的瞬时速度）时，用户中途再次点击或反向触发——整个逻辑无需 `AnimationController`、无需 `enum Phase` 状态机，也无需手写取消标志：

```flurry
struct SpringTrack {
    pos: f32,
    vel: f32,
}

{-
    RAII 守卫：无论动画是自然收敛、被新点击打断，还是父组件卸载，
    OSDCU 都会在退出时确定性归还 VSync 活跃动画计数并刷新最终视觉坐标。
-}
struct ActiveAnimGuard {
    active_counter: *u32,
}

impl Drop for ActiveAnimGuard {
    fn drop(*self) {
        self.active_counter.*.* -= 1u32;
    }
}

fn interruptible_card(
    spring: *SpringTrack,
    active_anims: *u32,
) -> #[SilverLoopOps, render_dirty] void
{
    var expanded = false;
    while true {
        -- 进入新一轮交互：等待点击或切换目标
        let ev = SilverLoopOps.next_event()#.await;
        ev match {
            .click => {
                expanded = not expanded;
            },
            .unmount => return,
            _ => continue,
        }

        -- 在内层作用域中启动异步弹簧动画，并与“下一次交互事件”竞速
        while true {
            let target = if expanded { 1.0f32 } else { 0.0f32 };
            let outcome = (do {
                let anim = run_spring(target, 260.0f32, 24.0f32)#;
                let next_ev = SilverLoopOps.next_event()#;
                -- 谁先到就由谁胜出；若用户中途再次点击，anim 子任务被立刻级联取消，
                -- ActiveAnimGuard.drop 确定性执行，且 spring.pos / spring.vel 保留打断瞬间值
                await_first(anim, next_ev)#
            }# {
                async run_spring(goal, k, c) => {
                    active_anims.* += 1u32;
                    let _guard = ActiveAnimGuard { active_counter: active_anims };
                    while true {
                        let tick = SilverLoopOps.next_vsync()#.await;
                        let force = (goal - spring.pos.*) * k - spring.vel.* * c;
                        spring.vel.* += force * tick.dt_secs;
                        spring.pos.* += spring.vel.* * tick.dt_secs;
                        render_dirty()#;
                        if f32_abs(goal - spring.pos.*) < 0.001f32
                            and f32_abs(spring.vel.*) < 0.001f32
                        {
                            spring.pos.* = goal;
                            spring.vel.* = 0.0f32;
                            render_dirty()#;
                            return;
                        }
                    }
                },
            });

            outcome match {
                .left(_) => break, -- 动画自然收敛，回到外层静止待机（0 VSync 唤醒）
                .right(interrupt_ev) => {
                    interrupt_ev match {
                        .click => {
                            -- 动画在半空中被打断：立刻带着当前 (pos, vel) 反向弹回
                            expanded = not expanded;
                        },
                        .unmount => return,
                        _ => {},
                    }
                },
            }
        }
    }
}
```

该控制链确立的三项运行时不变量：
1. **静止时 0 CPU / 0 帧回调**：动画收敛退出内层作用域后，组件直接挂起在 `next_event()` 上，退出 `VsyncHub` 广播队列（`vsync_waiter_count() == 0`），静止帧不触发任何 VSync 唤醒；
2. **中途打断零卡顿、零跳变**：新点击到达的同一微秒，`await_first` 通过 OSDCU 取消正在等待 `next_vsync()` 的 `run_spring` 子任务，在 `S0` 上确定性执行 `ActiveAnimGuard.drop`，保留此刻 `spring.pos` 与 `spring.vel`，随后下一轮循环立即以连续速度反向弹回；
3. **无锁且内存安全**：组件栈与动画子任务均在 UI 线程协作调度，共享指针的可变写入与生命周期覆盖由 Flurry 静态资源检查与结构化父子作用域共同保证无悬垂。

### 3.2 范式 2：手势多阶段编排（长按判定 -> 实时拖拽 -> 甩出回弹中途再抓取）

连续手势天然对应线性顺序控制流：局部坐标 `origin` 与瞬时速度 `last_vel` 直接保存在组件栈帧中，阶段切换即普通循环与 `await_first` 竞速：

```flurry
fn multi_phase_gesture_card(
    track: *SpringTrack,
) -> #[SilverLoopOps, AsyncRuntimeOps, render_dirty] void
{
    while true {
        let ev = SilverLoopOps.next_event()#.await;
        ev match {
            .pointer_down(start_x) => {
                -- 1. 长按判定：300ms 内若提前抬手或移出，sleep_ms 定时器自动取消
                let hold = await_first(
                    SilverLoopOps.next_event()#,
                    sleep_ms(300u64)#,
                )#;
                hold match {
                    .left(.pointer_up) => continue,
                    .left(.unmount) => return,
                    _ => {},
                }

                -- 2. 实时拖拽阶段：局部变量 origin / last_vel 直接驻留栈帧
                var origin = start_x;
                var last_vel = 0.0f32;
                while :drag_loop true {
                    let drag_ev = SilverLoopOps.next_event()#.await;
                    drag_ev match {
                        .pointer_move(curr_x, dt) => {
                            let dx = curr_x - origin;
                            origin = curr_x;
                            track.pos.* += dx;
                            if dt > 0.0f32 {
                                last_vel = dx / dt;
                            }
                            track.vel.* = last_vel;
                            render_dirty()#;
                        },
                        .pointer_up => {
                            -- 3. 甩出回弹并与再次 pointer_down 竞速：允许在回弹半空中一把抓回
                            let rebound = await_first(
                                run_spring_to_zero(track)#,
                                SilverLoopOps.next_event()#,
                            )#;
                            rebound match {
                                .left(_) => break drag_loop,
                                .right(.pointer_down(catch_x)) => {
                                    origin = catch_x;
                                    continue drag_loop;
                                },
                                .right(.unmount) => return,
                                _ => break drag_loop,
                            }
                        },
                        .unmount => return,
                        _ => {},
                    }
                }
            },
            .unmount => return,
            _ => {},
        }
    }
}
```

### 3.3 范式 3：防抖异步搜索 + 过期请求自动作废 + 加载微光动画同步消亡

搜索框每次输入新字符时，只需让外层竞速胜出并退出上一轮搜索作用域，结构化并发会自动完成三路联动清理：

```text
  按键输入 q1 ──► 进入搜索作用域 S(q1)
                    ├─ 1. sleep_ms(150) 防抖
                    └─ 2. 并发派生 fetch_results(q1)# 与 run_shimmer_animation()#
                                          │
  按键输入 q2 抵达 ───────────────────────┴─► 退出作用域 S(q1)
                                               ├─ 级联取消防抖定时器（若仍在防抖期）
                                               ├─ 取消在飞 HTTP 请求（向 uring_rt 提交 IORING_OP_ASYNC_CANCEL）
                                               ├─ 取消微光动画（OSDCU 确定性关闭 shimmer 状态）
                                               └─ 败者全部收敛后进入 S(q2)
```

该结构带来两项编译期与运行时联合保证：
1. **结构上杜绝过期响应覆盖新查询结果**：在进入 `q2` 作用域之前，`q1` 的在飞 `fetch_results` 任务已完成取消与清理收敛，其响应永远无法在 `q2` 之后写回界面状态；
2. **不泄漏动画定时器或网络句柄**：无需在每个早退分支手写 `stop_shimmer()` 或 `abort_controller.abort()`。

```flurry
struct ShimmerGuard {
    loading_flag: *bool,
}

impl Drop for ShimmerGuard {
    fn drop(*self) {
        -- 无论请求成功、失败还是被新按键打断，退出作用域即确定性关闭微光加载态
        self.loading_flag.*.* = false;
    }
}

pub async effect run_search_cycle(query: str);

fn debounced_search_controller(
    loading: *bool,
    results: *SearchResults,
) -> #[SilverLoopOps, AsyncRuntimeOps, SearchApiOps, render_dirty] void
{
    var pending_query: ?str = null;
    while true {
        if pending_query is null do {
            let ev = SilverLoopOps.next_event()#.await;
            ev match {
                .text_changed(q) => { pending_query = q; },
                .unmount => return,
                _ => continue,
            }
        }

        if pending_query is q? do {
            pending_query = null;
            let outcome = (do {
                let work = run_search_cycle(q)#;
                let next_ev = SilverLoopOps.next_event()#;
                await_first(work, next_ev)#
            }# {
                async run_search_cycle(query) => {
                    -- 1. 150ms 防抖；若期间抵达新按键，定时器被立即取消
                    sleep_ms(150u64)#.await;
                    loading.* = true;
                    let _shimmer = ShimmerGuard { loading_flag: loading };
                    render_dirty()#;

                    -- 2. 并发执行远端检索与加载微光动画；fetch 返回或外层取消即自动停动画
                    let fetch_task = fetch_results(query)#;
                    let _anim_task = run_shimmer_animation()#;
                    let items = fetch_task.await;
                    results.* = items;
                    render_dirty()#;
                },
            });

            outcome match {
                .left(_) => {},
                .right(.text_changed(next_q)) => {
                    -- 旧防抖/在飞请求/微光动画均已 OSDCU 收敛，无缝进入新一轮查询
                    pending_query = next_q;
                },
                .right(.unmount) => return,
                .right(_) => {},
            }
        }
    }
}
```

### 3.4 范式 4：嵌套组件卸载与异步清理（`UnwindingCancel`）

当弹窗、抽屉或标签页被关闭并丢弃其根 `StackInstance` 时：
- 调度器沿侵入式父子任务树自动级联取消整个子组件树、全部进行中的动画子任务与后台下载/订阅任务；
- 沿途所有活跃栈帧的 `Drop`（例如落盘未保存草稿、释放 GPU 纹理槽、关闭网络订阅）在 `UNWINDING_CANCEL` 保护下于调度器主栈 `S0` 按严格 LIFO 顺序安全执行完毕，再一次性将全部 256B–512B 池化栈槽归还来源 `BoundedStackPool`。

```flurry
struct TextureSlotGuard {
    slot_id: u32,
    released_count: *u32,
}

impl Drop for TextureSlotGuard {
    fn drop(*self) {
        -- 在驱动栈 S0 上按 LIFO 顺序确定性释放纹理槽，不占用子组件 512B 有界栈
        release_gpu_slot(self.slot_id.*);
        self.released_count.*.* += 1u32;
    }
}

fn nested_panel_controller(
    slot_id: u32,
    released_count: *u32,
) -> #[SilverLoopOps, AsyncRuntimeOps] void
{
    let _tex = TextureSlotGuard {
        slot_id: slot_id,
        released_count: released_count,
    };
    -- 子组件挂载在当前结构化作用域内；面板卸载时先取消并析构子组件，再析构 _tex
    let _child_a = spawn_child_widget(1u32)#;
    let _child_b = spawn_child_widget(2u32)#;
    while true {
        let ev = SilverLoopOps.next_event()#.await;
        if ev is .unmount do {
            return;
        }
    }
}
```

### 3.5 四大范式与底层机制协同总表

| 控制链范式 | 核心组合原语 | 触发取消/清理时的保证 | 栈内存与唤醒特性 |
|---|---|---|---|
| **可中断弹簧动画** | `run_spring` + `await_first` + `ActiveAnimGuard` | 纳秒级 OSDCU 取消旧动画，保留 `(pos, vel)` 连续交接 | 静止时 0 VSync 订阅、0 CPU 唤醒 |
| **多阶段连续手势** | `sleep_ms(300)` + `await_first` + 标签循环 `:drag_loop` | 300ms 内取消定时器；回弹半空抓取立即取消回弹并切回拖拽 | `origin` / `last_vel` 零分配驻留栈帧 |
| **防抖异步搜索** | `sleep_ms(150)` + `fetch_results` + `run_shimmer_animation` | 新按键一次级联取消防抖、在飞 `io_uring` 请求与微光动画 | 结构化杜绝过期响应写回与动画泄漏 |
| **嵌套组件卸载** | 树形 `StackInstance` + `UnwindingCancel` | 自顶向下取消、自底向上于 `S0` LIFO 执行全部 `Drop` | 卸载后组件栈槽与任务槽 100% 归零回收 |

---

## 4. Silver 现有包改造与旗舰 GUI Demo 规划

### 4.1 已有包需要补齐的能力

1. **`packages/silver_gui`**：
   - 统一 Layer 1 `pull_event` 与 [Proposal 0005](0005-cooperative-async-control-chain-and-1m-concurrency.md) 的 `async_rt` 调度器，对外暴露 `SilverLoopOps`（`next_event` / `next_vsync`）及开箱即用的 `await_first` / `interruptible_spring` / `debounced_task` 控制链原语；
   - 将 `app.fl` 从每帧经 `MountedNodeMeta` 复制重建升级为**保留 `LayoutScene` 差量 Patch**（通过 `DirtyMask` 精确标记脏子树，保证静态帧 0 布局、0 重绘，纯视觉帧 0 布局重算）；
   - 将 `StackInstance` 接入 `BoundedStackPool<512>`（依托 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 的 `bounded_stack_bytes` 静态认证与 Zero-TLS `.use(pool)`）。
2. **`packages/silver_draw` & `packages/silver_desktop`**：
   - 将 `DualRenderBackend` 从 CPU `RasterCanvas` + `SDL_UpdateTexture` 升级为 **Vulkan 1.3 Dynamic Rendering 单 Pass Instanced Analytic-SDF 渲染管线**（同时保留 `silver_raster` 作为无 GPU 环境与像素级黄金帧回归对照），确保高频打断动画稳定运行在 120–240 FPS（帧时间 `< 1 ms`）。

### 4.2 Silver 旗舰交互 Demo（展示控制链灵活性）

规划构建一个**“高密度可中断交互面板 + 实时并发控制树可视化”**桌面旗舰 Demo：
- 主画布同屏运行多个支持半空打断与反向抓取的物理弹簧卡片、带可取消微光动画的防抖实时检索栏，以及 **10,000+ 同时挂载的组件协程实例**；
- 侧边监控面板实时渲染 `task_tree_snapshot` 与活跃栈池统计数据，直观展示“点击打断动画 -> 旧任务纳秒级取消 + 瞬时速度无缝接力 + 活跃 `ActiveAnimGuard` 计数严丝合缝归零 + 10,000 个组件实例仅占数 MB 池化栈内存”。

### 4.3 保留 `LayoutScene` 差量 Patch 与单 Pass SDF 渲染数据流

为使高频动画（120–240 FPS）下的 CPU 端帧预算压低至亚毫秒级，`SilverApp` 与 `SdfInstanceBatch` 通过细粒度 `DirtyMask` 门控与零指针 GPU 实例缓冲协同工作：

| 帧变更类别（`DirtyMask`） | DSL 树重建 | 布局重算（Layout） | GPU 实例缓冲上传与重绘 | 典型触发场景 |
|---|---|---|---|---|
| **`Clean`（静态帧）** | 0（跳过） | 0（跳过） | 0（`render_if_dirty` 直接返回） | 动画收敛后静止待机 |
| **`VisualOnly`（纯视觉/动画帧）** | 0（跳过） | 0（跳过） | 仅原位烘焙 Track-1 弹簧偏移并提交单次实例化绘制 | `run_spring` / `run_spring_2d` 每帧推进 |
| **`TextOrStyle`（文本/样式原位更新）** | 原位差量 Patch | 仅脏子树局部重排 | 更新受影响 `SdfInstance` 槽位 | 按钮悬停高亮、计数器数字变化 |
| **`TopologyChanged`（节点增删重排）** | 拓扑回退重建 | 全量/子树重算 | 重建 `SdfInstanceBatch` 平面数组 | 展开折叠面板、弹窗挂载或卸载 |

每个 `SdfInstance` 采用严格 **144 字节（`9 x vec4`，std430 对齐）零指针 POD** 布局，整屏所有圆角矩形、边框、阴影与裁剪区经剪裁栈求交和视口/脏区剔除后，平铺进可复用的 `SdfInstanceBatch` 存储缓冲，在 Vulkan 1.3 Dynamic Rendering 下以 **`instanced_draw_calls == 1`** 的单 Pass 解析 SDF 绘制完成提交。

---

## 5. 实现与验证记录

本提案的核心控制链、编译器通用能力、差量布局与单 Pass SDF 批处理管线已全部落地并通过端到端验证：

1. **统一异步控制链原语与四大范式（`packages/silver_gui/src/control_chain.fl` + `runtime.fl`）**：
   - 落地 `FrameTick`、`SilverLoopOps`（`async next_vsync` / `async next_event`）、`render_dirty`、`run_spring` / `run_spring_2d`、`SpringState` / `SpringState2D`、`ActiveAnimGuard`（OSDCU 安全计数守卫）、零堆分配栈驻 `SyncWaitNode` 广播 `VsyncHub`（静止时 `vsync_waiter_count() == 0`，实现 0 帧唤醒）以及 `SilverLoopDriver`。
   - 完整实现并验证四大标志性控制链：
     - `interruptible_spring_card`（半空点击打断 + 速度无缝交接）；
     - `multi_phase_gesture_card`（300ms 长按判定 -> 实时拖拽 -> 回弹半空再抓取）；
     - `debounced_search_controller`（150ms 防抖 + 在飞检索/微光动画级联取消 + 结构化杜绝过期响应覆盖）；
     - `nested_panel_controller`（嵌套组件卸载 OSDCU LIFO 级联清理）。
   - `StackInstance.spawn_on_pool<P>` 通过 Zero-TLS `.use(pool)` 接入 `BoundedStackPool<slot_bytes>`，端到端实测 **10,000 个同时挂载的 `StackInstance` 组件协程** 与实时动画控制链共存，并在卸载后 0 泄漏回收全部槽位（`active_slots() == 0`）。
2. **编译器与运行时通用能力补齐**：
   - 在 `compiler/luna/src/host/fcu_continuations.rs`、`fcu_iir`、`builtin` 与 `packages/async_rt/src/runtime.fl` 落地 **O(1) 不可变祖先 Handler 快照**（`ExecCtx.ancestor_ev` + `flurry_ev_capture_slice` / `flurry_ev_swap_ancestor` / `flurry_ev_lookup`），支持同一 `LocalRuntime` 上多个相互隔离的 `SilverLoopDriver` 及其嵌套 `async` 子任务零 TLS 继承外层效应处理器。
   - 修复 `fcu_elab` 中 `elaborate_as_async_thunk` 保留外层函数效应行与 `OwnedExprKind::SelfValue` 闭包捕获，修复 `fcu_verify` 中 `ExprView::Closure` 的 `effect_handler_min_scope_depth` 重置，并将 `async_rt` 侵入式就绪队列升级为双向链表（`ready_unlink`），以支持取消处于就绪态的任务时 O(1) 摘链。
3. **保留 `LayoutScene` 差量 Patch（`packages/silver_gui/src/app.fl`）**：
   - `SilverApp` 升级为拓扑匹配原位差量 Patch + `DirtyMask` 门控 `render_if_dirty`：静态干净帧实现 0 DSL 构建、0 布局、0 重绘；纯视觉变更（如进度条或弹簧动画帧更新）实现 0 布局重算；文本与样式变更原位更新并保留 `LayoutScene`；节点拓扑结构变更时自动回退重建。
4. **单 Pass Instanced Analytic-SDF 批处理管线（`packages/silver_draw/src/sdf_pipeline.fl` + `backend.fl`）**：
   - 落地 **144 字节（`9 x vec4` std430 对齐）** 零指针 `SdfInstance` POD、可复用 `SdfInstanceBatch`（包含剪裁栈求交、视口与脏区剔除、Track-1 弹簧偏移烘焙、Vulkan 1.3 `VkBufferCreateInfo` / `VkRenderingInfo` / `VkImageMemoryBarrier2` 与单次实例化绘制计划 `instanced_draw_calls == 1`），同时保留 `silver_raster.RasterCanvas` 黄金帧像素对照。
   - **后续图形宿主集成边界**：真实 GPU 物理队列提交（`vkCreateDevice` / SPIR-V 着色器模块 / Wayland Swapchain 呈现）与交互桌面窗口主程序留作后续宿主图形集成任务。

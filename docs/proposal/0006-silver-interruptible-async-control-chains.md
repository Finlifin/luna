# Proposal 0006: Silver GUI 灵活异步控制链设计（可中断动画、手势切换与零样板交互）

- **状态**：Implemented (Core Control Chains, Retained Diff Patch, Instanced SDF Batcher & 10K Pooled Widgets Verified)
- **日期**：2026-12-13
- **关联提案**：
  - [Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射](0004-zero-tls-effect-abi-and-osdc-unwinding.md)
  - [Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构](0005-cooperative-async-control-chain-and-1m-concurrency.md)
- **关联设计稿**：`tmp/silver-design/{00-overview,01-stack-instance-and-event-loop,02-dsl-and-reactivity-bridge,03-async-and-scheduling}.md`

---

## 1. 核心定位：把 GUI 交互升级为一等可组合、可中断的控制链

传统声明式 GUI 框架（React / Flutter / SwiftUI / GPUI）在处理**连续交互与打断语义**时普遍存在结构性痛点：
- 必须手动拆出庞大的 `enum GestureState { Idle, Pressing, Dragging, Flinging, Cancelling }` 状态机；
- 启动动画需要手动持有 `AnimationController` / `Ticker` 句柄，在新事件到来时手写 `controller.stop()`、手工保存瞬时速度、再手动 `dispose()` 防止 VSync 回调泄漏；
- 异步数据加载与 UI 交互交织时（如防抖搜索、弹窗确认、拖拽时拉取预览），必须到处穿插 `CancellationToken` / `AbortController` / `mounted` 布尔检查，稍有遗漏就会出现**过期响应覆盖新状态**或**卸载后悬垂回调**。

Silver GUI 的杀手锏是：**将“组件栈实例（`pull_event`）+ 帧时钟（`next_vsync`）+ 异步效应（`async effect`）+ 结构化竞速取消（`await_first` / OSDCU）”合为一条零样板的直觉控制链**。

在这个模型下：
- **动画就是普通的 `while` 循环异步任务**；
- **打断一个异步动画就是一次 `await_first` 竞速胜出或退出作用域**（由 OSDCU 在 ~10 ns 内安全取消、自动运行 `Drop` 注销 VSync 订阅，并把当前位置与瞬时速度无缝交接给下一段动画）；
- **整棵组件树、动画树与网络请求树共享同一棵结构化 Task 树**，卸载父面板自动级联取消一切在飞动画与网络请求，且组件栈借助 `bounded_stack_bytes` + OSDCU 保持在 **256B–512B `BoundedStackPool`** 内。

---

## 2. 统一 GUI 控制链原语

Silver GUI 将输入事件流、VSync 帧时钟与异步后台工作统一纳入 `async effect` + 协作竞速模型（与 `async_rt` / `uring_rt` 共享同一套控制链协议）：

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

> **零染色与热插拔**：组件函数无需写成特殊的 `async` 语法，只需把需要的效应（如 `#SilverLoopOps`、`#theme_ctx`、`#locale_ctx`）写在效应行中；测试时可接入确定性虚拟帧时钟（逐帧精确步进断言任意毫秒的动画坐标与打断瞬间），桌面运行时则接入真实 VSync 合成器节拍。

---

## 3. 四大标志性灵活控制链范式

### 范式 1：实时打断异步弹簧动画并无缝交接速度（Interruptible Spring Handoff）

用户在卡片正滑向展开态（进度 40%、尚有向右速度）时突然点回或再次拖拽——无需任何 `AnimationController`、无需 `enum Phase`、无需手写 `cancel_flag`：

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

        -- 在内层作用域中启动异步弹簧动画，并与“下一次交互事件”竞速！
        while true {
            let target = if expanded { 1.0f32 } else { 0.0f32 };
            let outcome = (do {
                let anim = run_spring(target, 260.0f32, 24.0f32)#;
                let next_ev = SilverLoopOps.next_event()#;
                -- 谁先到就由谁胜出；若用户中途再次点击，anim 子任务被立刻级联取消，
                -- ActiveAnimGuard.drop 确定性执行，且 spring.pos / spring.vel 保留打断瞬间值！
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
                .left(_) => break, -- 动画自然收敛，回到外层静止待机（0 VSync 唤醒！）
                .right(interrupt_ev) => {
                    interrupt_ev match {
                        .click => {
                            -- 动画在半空中被打断：立刻带着当前 (pos, vel) 反向弹回！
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

**看这条控制链的威力**：
1. **静止时 0 CPU / 0 帧回调**：动画收敛退出内层作用域后，组件挂起在 `next_event()`，不再订阅 VSync；
2. **中途打断零卡顿、零跳变**：新点击到达的同一微秒，`await_first` 通过 OSDCU 取消正在等待 `next_vsync()` 的 `run_spring` 子任务，执行 `ActiveAnimGuard.drop`，保留当前 `(pos, vel)`，下一行立刻无缝衔接反向弹簧；
3. **无锁且线程安全**：组件栈与动画子任务均在 UI 线程调度，指针可变共享由 Flurry 资源检查静态保证无悬垂。

### 范式 2：手势多阶段编排（长按判定 -> 实时拖拽 -> 甩出回弹中途再抓取）

- `await_first(next_event(), sleep_ms(300))` 一行表达长按判定（300ms 内移出或抬手自动取消定时器）；
- 进入拖拽循环后直接把局部 `origin`、`last_vel` 留在栈帧里；
- 松手后启动回弹弹簧动画并与 `pointer_down` 竞速——用户随时可以在卡片回弹半空中一把“抓回来”继续拖，直接跳回拖拽循环，整段逻辑完全是线性可读的普通控制流！

### 范式 3：防抖异步搜索 + 过期请求自动作废 + 加载微光动画同步消亡

- 每次按键重新进入搜索作用域：
  1. 先 `sleep_ms(150)` 防抖；
  2. 再并发派生 `fetch_results(query)#` 与 `run_shimmer_animation()#`；
  3. 只要下一次按键抵达，外层竞速/作用域退出**一次级联取消**防抖定时器、在飞 HTTP 请求（向 `uring_rt` 发出 `IORING_OP_ASYNC_CANCEL`）以及微光动画；
  4. **结构上不可能发生过期响应覆盖新查询结果**，也不可能泄漏动画定时器。

### 范式 4：嵌套组件卸载与异步清理（`UnwindingCancel`）

- 弹窗/标签页关闭时丢弃其 `StackInstance`：
  - OSDCU 自动级联取消子组件树、全部进行中的动画与后台下载任务；
  - 各个栈帧的 `Drop`（例如保存草稿、释放 GPU 纹理槽、关闭网络订阅）在调度器主栈 `S0` 上按 LIFO 顺序安全执行完毕，再归还全部 256B–512B 栈槽。

---

## 4. Silver 现有包改造与旗舰 GUI Demo 规划

### 4.1 已有包需要补齐的能力
1. **`packages/silver_gui`**：
   - 统一 Layer 1 `pull_event` 与 Proposal 0005 的 `async_rt` 调度器，提供 `SilverLoopOps`（`next_event` / `next_vsync`）与开箱即用的 `await_first` / `interruptible_spring` / `debounced_task` 控制链原语；
   - 将 `app.fl` 从每帧通过 `MountedNodeMeta` 复制重建升级为**保留 `LayoutScene` 差量 Patch**（`DirtyMask` 精确标记脏子树，静态帧 0 布局、0 重绘）；
   - 将 `StackInstance` 接入 `BoundedStackPool<512>`（依赖 Proposal 0004 `bounded_stack_bytes` + `.use(pool)`）。
2. **`packages/silver_draw` & `packages/silver_desktop`**：
   - 将 `DualRenderBackend` 从 CPU `RasterCanvas` + `SDL_UpdateTexture` 升级为真正的 **Vulkan 1.3 Dynamic Rendering 单 Pass Instanced Analytic-SDF 渲染管线**（保留 `silver_raster` 作无 GPU/黄金帧对照），确保高频打断动画稳跑 120–240 FPS（< 1 ms 帧时间）。

### 4.2 Silver 旗舰交互 Demo（展示控制链灵活性）
构建一个**“高密度可中断交互面板 + 实时并发控制树可视化”**桌面 Demo：
- 同屏展示多个可随时半空打断/反向抓取的物理弹簧卡片、防抖实时检索栏（带可取消加载动画）与 **10,000+ 挂载组件协程实例**；
- 右侧面板实时渲染 `task_tree_snapshot` 与活动栈池统计（展示“点击打断动画 -> 旧任务纳秒级取消 + 速度无缝接力 + 活跃 `ActiveAnimGuard` 计数严丝合缝归零 + 10,000 组件仅占数 MB 栈内存”）。

---

## 5. 实现与验证记录

1. **统一异步控制链原语与四大范式（`packages/silver_gui/src/control_chain.fl` + `runtime.fl`）**：
   - 落地 `FrameTick`、`SilverLoopOps`（`async next_vsync` / `async next_event`）、`render_dirty`、`run_spring` / `run_spring_2d`、`SpringState` / `SpringState2D`、`ActiveAnimGuard`（OSDCU 安全计数守卫）、零堆分配栈驻 `SyncWaitNode` 广播 `VsyncHub`（静止时 `vsync_waiter_count() == 0`，0 帧唤醒）以及 `SilverLoopDriver`。
   - 完整实现并验证四大标志性控制链：`interruptible_spring_card`（半空点击打断 + 速度无缝交接）、`multi_phase_gesture_card`（300ms 长按判定 -> 实时拖拽 -> 回弹半空再抓取）、`debounced_search_controller`（150ms 防抖 + 在飞检索/微光动画级联取消 + 结构化杜绝过期响应覆盖）及 `nested_panel_controller`（嵌套组件卸载 OSDCU LIFO 级联清理）。
   - `StackInstance.spawn_on_pool<P>` 通过 Zero-TLS `.use(pool)` 接入 `BoundedStackPool<slot_bytes>`，端到端实测 **10,000 个同时挂载的 `StackInstance` 组件协程** 与实时动画控制链共存并 0 泄漏回收全部槽位（`active_slots() == 0`）。
2. **编译器与运行时通用能力补齐**：
   - 在 `compiler/luna/src/host/fcu_continuations.rs`、`fcu_iir`、`builtin` 与 `packages/async_rt/src/runtime.fl` 落地 **O(1) 不可变祖先 Handler 快照**（`ExecCtx.ancestor_ev` + `flurry_ev_capture_slice` / `flurry_ev_swap_ancestor` / `flurry_ev_lookup`），支持同一 `LocalRuntime` 上多个隔离 `SilverLoopDriver` 及其嵌套 `async` 子任务零 TLS 继承外层处理器。
   - 修复 `fcu_elab` 中 `elaborate_as_async_thunk` 保留外层函数效应行与 `OwnedExprKind::SelfValue` 闭包捕获，修复 `fcu_verify` 中 `ExprView::Closure` 的 `effect_handler_min_scope_depth` 重置，并将 `async_rt` 侵入式就绪队列升级为双向链表（`ready_unlink`）以支持取消就绪态任务时 O(1) 摘链。
3. **保留 `LayoutScene` 差量 Patch（`packages/silver_gui/src/app.fl`）**：
   - `SilverApp` 升级为拓扑匹配原位差量 Patch + `DirtyMask` 门控 `render_if_dirty`：静态干净帧 0 DSL 构建、0 布局、0 重绘；纯视觉变更（如进度条/弹簧帧更新）0 布局重算；文本/样式变更原位更新保留 `LayoutScene`；拓扑变更自动回退重建。
4. **单 Pass Instanced Analytic-SDF 批处理管线（`packages/silver_draw/src/sdf_pipeline.fl` + `backend.fl`）**：
   - 落地 144 字节（`9 x vec4` std430 对齐）零指针 `SdfInstance` POD、可复用 `SdfInstanceBatch`（剪裁栈求交、视口/脏区剔除、Track-1 弹簧偏移烘焙、Vulkan 1.3 `VkBufferCreateInfo` / `VkRenderingInfo` / `VkImageMemoryBarrier2` 与单次 instanced draw 计划 `instanced_draw_calls == 1`），同时保留 `silver_raster.RasterCanvas` 黄金帧像素对照。
   - 注：真实 GPU 物理队列提交（`vkCreateDevice` / SPIR-V 着色器模块 / Wayland Swapchain 呈现）与交互桌面窗口主程序留作后续宿主图形集成任务。

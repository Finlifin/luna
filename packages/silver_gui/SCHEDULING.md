# Silver 组件调度

对应设计文档 [组件栈与事件](https://github.com/Finlifin/luna/blob/337af202d8197cfc4856a8fa490d0673a8b5910a/tmp/silver-design/01-stack-instance-and-event-loop.md)、[响应式更新](https://github.com/Finlifin/luna/blob/337af202d8197cfc4856a8fa490d0673a8b5910a/tmp/silver-design/02-dsl-and-reactivity-bridge.md)、[帧调度](https://github.com/Finlifin/luna/blob/337af202d8197cfc4856a8fa490d0673a8b5910a/tmp/silver-design/03-async-and-scheduling.md) 和 [双轨动画](https://github.com/Finlifin/luna/blob/337af202d8197cfc4856a8fa490d0673a8b5910a/tmp/silver-design/05-layout-scene-and-rendering.md)。

## 从窗口到组件

`DesktopSession<T>` 持有原生窗口、SilverApp 和模型。T 实现 Component、DesktopController 与 Animator。系统首次调用 view，随后通过 pull_event 恢复根栈和订阅栈。计算器的[布局](../../demos/silver/calculator/src/layout/mod.fl)和[事件处理](../../demos/silver/calculator/src/layout/controller.fl)使用 [MountedState](MOUNTING.md) 提供这三个接口。下表列出兼容入口，自动投影不需要分配 watch 或 binding。

| DSL 属性 | 用途 |
| --- | --- |
| tag | 交互目标。命中无标签子节点时向父级查找最近的标签 |
| watch | 当前桌面会话中 0 到 63 的状态位。共享同一位的控件由同一个子栈处理 |
| binding | 当前场景中唯一的更新地址。调用 set_label 或 patch_binding 时使用 |
| motion_slot | 传给 Animator.sample 的采样编号，独立于布局和交互区域 |

相同 watch 的多个标签共享一个更新范围。没有订阅者的位送到根栈。桌面适配层目前建立根与直接子级两层，直接使用 FrameScheduler 时可以建立多层父子关系。每个子栈共享模型，在 UI 线程顺序访问它。键盘事件先交给根栈，指针激活按目标标签路由。按下与抬起须命中同一标签才会激活。

## 组件等待与任务生命周期

通过 `session.watch_widget(bit, factory)` 给某个 watch 注册栈入口。入口签名为 `fn(*T, *SilverApp) -> #widget_wait CoroutineStep`。未注册的 watch 继续使用 DesktopController。以下四个函数共用一个带 Wake 参数的类型化 prompt。旧的底层效果标注 `#pull_event` 需迁移到 `#widget_wait`，调用点 `pull_event()#` 保持不变。

| 调用 | 恢复条件 |
| --- | --- |
| `pull_event()#` | 下一条投递到该槽的事件 |
| `next_frame()#` | 组件可见时的下一次帧脉冲，返回 FrameTick |
| `await_completion()#` | 当前槽位和代次收到的完成令牌，类型为 u64 |
| `frame_yield()#` | 提交后尚有空闲预算，连续让出推迟至下一轮 |

等待特定事件时保留其他输入。相邻的指针样本、悬停和状态更新各自合并。卸载时，等普通事件的栈收到 unmount，其他等待点直接放弃续体，由析构器释放资源。需要统一清理的逻辑应放在 Drop 中。

`run()` 和 `run_with(control)` 共用 UI 线程的 LocalRuntime。后者启动可使用 `.await` 的异步控制链。窗口、帧截止时间和异步计时器共享一次可中断的 ppoll 等待。控制链使用 SilverLoopOps.next_vsync 与组件读取同一帧时钟，通过 request_close 请求退出。

使用 [SilverDmaFeed](../silver_window/README.md) 的窗口会合并外部帧通知。桌面循环在回收在途工作后读取就绪标记，激活模型采样，同时按已挂载的 `framebuffer` 节点标记绘制区域。帧到达本身不触发布局。应用不必再给视频组件绑定序号，也不必实现下述通用钩子。

其他外部生产者可在发布数据后向 `DesktopWindow.wake_fd()` 写入一个非零的 u64。该 eventfd 由窗口持有，与合成回执共享，跨窗口生命周期使用时须先复制描述符。通知可能合并，生产者应保留最新值。桌面循环回收在途帧后、休眠前检查 `DesktopController.inputs_ready()`。就绪时激活模型栈并请求呈现，仍遵守窗口帧许可和在途限制。默认返回 false。

挂载模型实现 `MountableView.inputs_ready()` 时，应按未消费的版本判断就绪，直到 `sample_inputs` 读取新值。检查可能重复执行，不能在其中消费通知。只依赖外部时钟的模型可在采样后返回 false，等下一次发布再唤醒。

在异步操作开始前保存 `driver.owner(bit)` 返回的 SlotId。使用 `bind_task(bit, task.task_id())#` 登记任务子树，每个 watch 同时只拥有一棵。替换、移除订阅、组件自行结束或会话退出都会清理已登记的任务。正常结束用 finish_task 清除对应登记。使用保存的 SlotId 调用 `post_completion(id, token)`，通道满时返回 false，调用者决定重试或丢弃。过期代次会被调度器丢弃。driver 仅在 UI 线程使用。

## 帧阶段

1. Wayland 支持单调时钟的 wp_presentation 时，FramePacer 读取呈现时间和刷新间隔，结合 UI 工作耗时安排唤醒。尚无反馈时使用配置周期。空闲超过五个刷新周期后，若已有 GPU 提交在途，先按半个周期安排下一次准备工作，收到新反馈后恢复相位调度。指针移动按预计呈现时间限幅预测，按下和释放按原始坐标判定。
2. Urgent 先派发输入，帧脉冲只恢复登记的可见等待者。重新等待的组件进入下一批。隐藏的组件保留等待状态，重新可见后恢复登记。
3. Normal 合并同一槽的 DirtyMask，按深度从浅到深处理。每个槽先投递完成令牌，再派发合并后的 state_update。set_label 原地更新固定尺寸单行文字，patch_binding 只重建目标分支。
4. UI 推进布局和 Track 2，提交变化的图元。Vulkan 合成线程独立采样 Track 1，负责提交和呈现。
5. run_idle 只在下次唤醒前的剩余预算内执行。预算在任务之间检查，单个任务须主动让出。空闲任务造成的画面变化会触发下一次更新。

## 桌面帧所有权

`DesktopSession.run` 在 Vulkan 可用时启动常驻合成线程。组件栈、模型、排版、字形生成和输入只在 UI 线程运行。每次逻辑提交按序号奇偶选取 `RasterPort` 的两个 `FrameArena` 之一。合成线程可以多次呈现同一个提交，呈现帧号与提交序号分别计数。

1. UI 把图元编译成连续的 144 字节 SDF 实例、层索引和弹簧参数。记录中没有 UI 对象指针。字形像素按图集代次和条目数复制到每个槽，尺寸变化也会使缓存失效。定长记录使用类型化线性存储，复用时将长度归零，保留峰值容量。
2. UI 以 release 发布 `published`。合成线程以 acquire 读取新序号，接管新槽后以 release 写入 `taken`。UI 观察到两者相等才可重写旧槽。输入可以在当前提交完成前准备下一份快照。只保留一份待发布快照，后续更新可覆盖它。
3. 合成线程使用独立的 Wayland 事件队列和 surface wrapper 等待帧回调。没有正在运行的合成弹簧时，布局快照可以提前执行 `vkQueueSubmit2`，收到帧回调后再执行 `vkQueuePresentKHR`。无可用交换链图像时先进入可中断的回调等待。合成弹簧运行时仍在回调后采样和提交，避免采样值在等待中变旧。两套由 fence 保护的上传缓冲各自按提交序号缓存实例。重复采样时只更新每层 48 字节的变换、透明度、父索引和裁剪数据。每次呈现仍绘制整张交换链图像。
4. 信号量用于空闲休眠和提交回执。新提交完成或发生错误时通过 eventfd 通知窗口。纯合成帧无需唤醒组件栈。退出时单独的 eventfd 可中断被遮挡窗口的回调等待，join 之后才释放窗口资源。

## 两条动画轨道

固定布局的组件可用 `spring_slot` 绑定一个标量弹簧。创建时指定初始值、目标、刚度和阻尼系数，默认水平位移。下例演示在构造场景时分配槽，在组件 view 中绑定，再在一次状态更新中改目标。

```flurry
let slot = app.add_spring(
    SpringTrack.new(0.0f32, 24.0f32, 180.0f32, 24.0f32)
        .for_property(SpringProperty.offset_y)
        .with_velocity(8.0f32),
);
-- 在 view 中使用保存下来的 slot
button { "Move", spring_slot: slot, tag: 23u32 }#
-- 后续交互
let shown = app.presentation(slot);
let changed = app.retarget_spring(slot, 0.0f32);
```

- Track 1 支持 `offset_x`、`offset_y`、`opacity`、`scale`、`rotation`、`clip_width`、`clip_height`。位移与裁剪用逻辑像素，旋转用弧度。旋转和等比缩放以组件中心为原点。可以嵌套组件组合不同属性，子树内的字形与阴影参与变换。
- 合成线程保留速度和位置，按实际时间差分步积分，弹簧收敛后休眠。展示态原子回读返回最后一次成功提交呈现时的 `value`、`velocity` 和 `frame_number`。该帧号不代表显示器已扫描到这一帧。命中测试逆向应用合成变换，逻辑布局保持原位。
- Track 2 组件可在 next_frame 恢复后直接用 set_visual 更新 binding。兼容路径让 DesktopController.tick 在独立的组件栈中等待帧，停止后等待输入唤醒。Animator.sample 按缓存索引访问可见的 motion_slot。组件自定义代码无法自动迁移到合成线程。CSV Inspector 的宽度过渡属于这一类。
- GUI 组件在布局、命中测试和绘制阶段保留小数边界，停稳后也沿用这一规则。直接使用 LayoutScene 时仍可通过 NodeFlags.snap_pixels 对齐像素。宽度弹簧接近目标且降至低速后，在最后四分之一物理像素内以连续的速度切入匀减速，抵达目标时速度为零。中途反向会从当前宽度和速度接续。
- CPU 回退和无窗口像素测试保留原有软件绘制与手动步进路径。独立层采样、双槽交换与 GPU 层缓冲仅在 Vulkan 桌面路径启用。

## 构建与验证

需要 Wayland 开发环境、含 presentation-time.xml 的 wayland-protocols、xkbcommon、Vulkan 头文件与加载器、glslc。修改 `packages/silver_draw/native` 中的着色器或 Vulkan 实现后，重新构建窗口库并更新应用旁的库。以下命令从仓库根目录运行。最后两项需要 Vulkan 验证层和可用的 Wayland 会话。

```sh
packages/silver_window/native/build.sh
LEDGER_REBUILD=1 SILVER_TRACE=1 demos/silver/csv_editor/run.sh
LD_LIBRARY_PATH="$PWD/packages/silver_window/target/native" SILVER_VULKAN_TEST=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation target/cargo/debug/luna test packages/silver_gui
SILVER_WINDOW_TEST=1 SILVER_VULKAN_TEST=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation packages/silver_window/native/build.sh
```

启动日志中的设备名称和首帧 `vkQueueSubmit2` 实例数可用于确认桌面路径。`desktop_autonomous_compositor` 在 UI 休眠期间验证动画、改目标、停稳与命中。desktop_shared_clock 验证真实窗口中组件帧、空闲恢复、异步计时器和主动关闭。watch_task_cancellation 验证任务取消、旧代次消息过滤和组件自行结束。原生测试覆盖六帧交换链提交与呈现，以及无帧回调时的中断。

## 动态集合与生命周期

普通 UiChildren 按兄弟位置更新，回收删除的场景节点。需要保留组件栈内状态时用 FrameScheduler.keyed_list 创建列表，传入稳定的 u64 键和创建函数给 reconcile。重复键会拒绝整批更新。重排只改变索引顺序，删除才卸载栈，旧队列项通过代际编号失效。使用 clear_list 主动释放所有行。

VirtualWindow.fit 按总长度、首行、可见数和预留量生成半开区间。固定顺序的数据可直接使用 virtual_list。可排序数据要将窗口中的稳定记录键传给 reconcile。窗口的场景内容仍由调用方构造。组件槽按历史最大窗口复用。

## 实现边界

- 目前显式声明 watch 和 binding。State 可以共享 DirtyMask，尚无从任意表达式自动推导依赖的编译期绑定。
- 合成在进程内完成。当前没有跨进程动画协议、通用自定义 shader 参数或可变字体轴绑定。UI 产生新快照时仍遍历可见场景。
- 组件栈的四种等待由同一个 prompt 分派。直接 .await 位于异步控制链。LocalRuntime 不自动将阻塞 I/O 或 CPU 密集任务转移到工作池。

二维视口使用 `VirtualGrid.new(rows, columns)`。挂载时用 `cell(slot)` 把可见槽位映射到数据行列，空白尾格由数据源决定显示内容。滚动使用 `scroll_to`，选区移出视野时使用 `reveal`。数据修改后调用 `invalidate(row, column)`，视口外的记录在进入视口时统一读取。帧内重复修改同一单元格只入队一次。原点变化时用最终坐标重新绑定全部可见槽位。用一个状态位通知组件，在更新阶段循环取 `next_dirty()` 即可。槽位与数据记录的身份相互独立，需要保留记录级协程状态时使用稳定键。

## 后端选择与测量

默认依次尝试原生 Vulkan、硬件 WebGPU 和 CPU。启动前可用 `session.use_renderer(BackendKind.vulkan_native)` 或 `session.use_renderer(BackendKind.wgpu_native)` 强制选择队列，初始化失败返回 4。WebGPU 模块构建方法见 [silver_window](../silver_window/README.md)。选择 `BackendKind.wgpu_fallback` 跳过 Vulkan 初始化，使用 wgpu_kit 的渲染图、命令编码和 Silver CPU 参考光栅器，经共享内存呈现。已经绑定 DMA 源的窗口需要 Vulkan。

`session.profile_renderer(true)` 向 stderr 输出每帧的 `silver render_us`。两条 GPU 路径记录合成采样到提交的主机耗时，包含驱动可能发生的等待。参考路径记录 submit_frame 的 CPU 耗时。两者都不包括呈现等待。设置环境变量 `SILVER_TRACE=1` 可另外记录 Wayland 指针按钮回调和支持单调时钟的 wp_presentation 呈现时间，单位为纳秒。测试时隔离输入和动画，避免把独立合成帧当成操作结果。

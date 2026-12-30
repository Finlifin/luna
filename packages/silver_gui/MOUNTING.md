# 声明式挂载

[设计 07](https://github.com/Finlifin/luna/blob/337af202d8197cfc4856a8fa490d0673a8b5910a/tmp/silver-design/07-declarative-mounting.md) 中的计算器与表格已迁移到 `MountedState<Model, Change, Message>`。它拥有模型和 `BindingSet`，通过 [DesktopSession](SCHEDULING.md) 接收窗口事件。布局声明放在 `compose`，业务更新放在 `receive`。模型通过 `publish` 发布具体变化，框架负责合并和写回。

## 声明一次，更新局部

[计算器](../../demos/silver/calculator/src/layout/mod.fl)用同一个投影生成首次显示和后续文字。下面截取结果区的核心写法，省略了运动属性。

```flurry
scope.text(Change.display, label {
    "", width: 436px, height: 70px,
    font_px: 63u16, single_line: true, text_align: 1.0f32,
}#, Orbit.result_label, .color = Orbit.result_ink)
```

- `scope.text` 将文本和可选颜色投影到保留节点。固定尺寸单行文字更新局部绘制区域，内容决定尺寸时重新测量并使布局失效。
- `scope.bind` 用于子树，投影接收模型和索引。只有发布对应信号才会重新调用投影。对绑定结果调用 `.motion(...)` 会覆盖投影根节点的动画，后续更新保留这个外层配置。`scope.also` 给最近登记的投影添加另一个输入。多个输入在同一轮触发时只投影一次。
- `scope.width` 通过布局轨道修改宽度。子树的独立变换用 [Motion](MOTION.md)，颜色和其他效果可由 `Animator` 提供。
- `scope.action(tag, message)` 登记交互目标，`scope.message(tag)` 返回业务枚举。标签属于窗口输入层。自动绑定有独立代次和命名空间，卸载后即使布局复用同一个槽，旧通知也不会调用投影。
- `scope.refresh()` 重新执行整个声明，适合切换主题。主题上下文通过 direct passing 交付，读取主题不会隐式订阅。

## 控件与消息

[播放器](../../demos/silver/player/src/main.fl)把定位命令和时间轴声明在一起。

```flurry
let timeline = slider { 0.0f32, width: 960px, height: 20px }#;
scope.on(Command.scrub, scope.value(Change.position, timeline, Player.fraction))
```

- `scope.on(message, node)` 为没有 tag 的控件按本次挂载的登记顺序分配标签。通过 `scope.message(tag)` 取回命令。投影更新保留外层标签。需要跨重排保持身份的动态列表使用显式 `scope.action`，同一窗口内要避免与自动标签重复。
- `scope.value(input, node, project)` 适用于 slider 和 progress。按模型投影出 0 到 1 的比例，裁剪后未变化则跳过更新。数值变化只标记绘制区域。
- `slider` 用实际轨道映射指针，捕获后允许拖出边界，按下和拖动派发 `WidgetEvent.value_changed(tag, value)`，释放时补发尚未送达的最终值。模型决定是否接受，随后发布对应信号。聚焦时方向键调整 1%，Page Up 和 Page Down 调整 10%，Home 和 End 定位两端。RTL 下水平键位和轨道方向同步翻转。
- `secondary_button` 默认使用卡片色。`toggle_button { title, selected, ... }` 根据模型选中状态切换主题颜色。两者都发送普通 action，显式外观优先。可独立追加 `.motion(...)`。静态句柄版本使用 `fixed.slider`、`fixed.secondary_button` 和 `fixed.toggle_button`。

## 固定子树与异构句柄

当子组件种类和顺序已知时，用 `fixed` 声明元组。下例在提供 `theme_ctx` 的上下文中构建一个标签和一组横向排列的按钮、进度条。

```flurry
let children = (
    fixed.label { "同步", height: 24px }#,
    fixed.group(hbox {}, (
        fixed.button { "开始", width: 80px }#,
        fixed.progress { 0.25f32, width: 120px }#,
    )),
);
var slots = (
    Handle<.label>.new(),
    fixed.group_slots((Handle<.button>.new(), Handle<.progress>.new())),
);
let _ = scope.present_fixed(model, app, slots.ref, vbox {}, children)!;
slots.elem_ptr(0usize).set_text(app, String.from_str("完成"))!;
```

`present_fixed` 要求根容器和 `fixed.group` 的容器为空且未绑定。每层的元组长度和对应组件种类在特化时校验。框架用 `inline for` 展开每个固定位置，直接向场景挂载或就地更新。声明中的临时 UiNode 随挂载消费，固定兄弟节点无需收集进 Vec。句柄保存绑定代次，通过 `current(app)` 查询当前节点，卸载后返回 null。请勿跨帧缓存裸 NodeId。

[计算器根布局](../../demos/silver/calculator/src/layout/mod.fl)把显示区、历史、分隔线和键盘放在同一个元组里。用 `fixed.subtree<.history>(...)` 可以让固定槽位承载动态子树，历史内部的 branch 和 each 继续按自身规则协调。组件在 `MountableView` 和 `MountedState` 指定同一个 `.H` 句柄元组类型，`init_slots` 初始化一次，`present_view` 负责挂载和刷新。刷新只更新场景，提交仍交给原调度器。构造局部绑定集时调用 `scope.fresh()` 保留刷新目标。仅在动态父组件需要一个完整 UiNode 时调用 `fixed.into_tree`，这条兼容路径会构造子节点 Vec。

## 动态集合

`repeat` 按位置匹配，长度变化只增删尾部。`branch` 仅执行选中的构建器。切换分支时卸载旧节点并清理焦点。最后一个使用某个 watch 的节点卸载时，桌面调度器在下一次协调时取消旧任务，即便新分支使用相同的 watch 位。

`each(count, key, build)` 在父节点下按 u64 键匹配。重复键在修改场景前返回 `GuiErr.DuplicateKey`。移动保留场景节点、焦点和合成轨道。组件种类改变时重新挂载。计算器历史以记录序号为键，数值相同的记录仍各自独立。

[CSV 视口](../../demos/silver/csv_editor/src/editor/layout.fl)用 `scope.cell` 按行优先顺序登记可见槽。调用 `scope.virtual_grid` 消费数据源的失效队列，`invalidate_effect` 只更新视觉属性。异步取数应保留发起时的 GridCell，完成后在同一视口调用 `current` 核对代次。视口离开后再返回同一地址也会拒绝旧结果。

## 实现边界

普通 vbox、hbox 等变参入口仍构造 UiNode 与 Vec。固定元组路径单独启用，声明与句柄类型需要显式配对。渲染场景、投影表和动态集合仍使用运行时存储。绑定的局部位集按 64 项分块，桌面适配器只占一个唤醒位。信号查找目前遍历该作用域的普通订阅，虚拟单元格按槽直接寻址。投影使用具名函数，分支与集合构建器接受闭包。

持有任意捕获的长期投影、按键跳过未变化条目的构建，以及排序后的持久数据源键仍待接入。当前每个绑定集支持一个矩形视口。独立任务继续使用 watch 和调度器 SlotId，普通布局节点不分配协程栈。

## 验证

从仓库根目录运行 `luna test packages/silver_gui`、`luna test demos/silver/calculator` 和 `luna test demos/silver/csv_editor`。执行 `python3 -B packages/silver_gui/tests/properties.py` 检查合法属性、四类错误属性，以及句柄元组的正序、错序和长度不匹配用例。重复参数在调用点诊断，其他三类在构建时特化收集器才会报告，当前 `luna check` 不覆盖这些特化。

运行 release 版 `csv_editor --bench` 可分别读取数据源和 GUI 时间，单位为微秒。基准断言每次单格编辑只刷新一个源单元格，滚动和编辑不增加布局次数和已分配场景槽位。

## 自绘画布

[SVG Viewer](../../demos/silver/svg_viewer/src/viewer.fl) 演示了如何让同一个模型实现
`Component` 与 `CanvasView`。在 `view` 中声明一个有唯一 tag 和不透明纯色背景的
`canvas`，将 tag 传给 `CanvasConfig`。`CanvasSurface.run` 处理窗口事件、帧就绪和尺寸变化。
离屏测试使用 `CanvasSurface.new`、`input` 和 `draw`。

- `prepare` 在需要重画时接收逻辑窗口尺寸。用 `Viewport` 保存文档尺寸、适应窗口模式和手动缩放位置。
  `wheel` 按指针位置缩放，`document_point` 将窗口坐标转换成文档坐标。
- `canvas_event` 中的指针位置和拖动增量使用逻辑像素。左键或中键在画布内按下后捕获拖动，
  对应按键释放、离开窗口或失焦时取消。返回 true 请求重绘。直接修改模型后可调用
  `request_repaint`，同一帧内的多次请求会合并。
- `paint` 的目标使用物理像素。用 `frame.pixels` 转换逻辑矩形。即使组件树没有变化，
  每次重绘都会先在画布范围内恢复背景，再执行绘制。返回 false 会丢弃本次局部绘制并刷新错误提示。
  画布以外的工具栏等组件不受清除操作影响。

当前同步软件路径支持单个无重叠的矩形画布。独立渲染线程和 GPU 外部视频源继续使用各自的提交路径。

## 滚动容器

`ScrollState` 保存单轴的内容长度、可视长度、当前位置和动画目标。尺寸与输入均用逻辑像素。
`scroll_to`、`scroll_by` 和 `ensure_visible` 默认立即生效，传 `.animate = true` 可平滑滚动。
`scroll_by` 返回越过边界的剩余距离。

- 普通内容用 `ScrollView.new(.vertical, size, content_height)` 创建持久状态，
  组合时调用 `view.wrap(tag, child, ink)`。横向改用 `.horizontal` 和内容宽度。
- 虚拟列表在可视区内自行定位子项，调用 `view.layer(tag, children, ink)` 添加裁剪和滑块。
  `VirtualGrid.scroll_view` 按固定单元格尺寸建立视图，`apply_scroll` 在跨过单元格边界时才重新绑定。
- 需要单独留出轨道的布局可用 `view.bar.node(tag, view.state, ink)`。
  `ScrollStyle` 分开设置命中宽度、常态和悬停宽度、延时与淡出时间。

使用唯一的 tag。桌面按命中路径派发 `WidgetEvent.scroll(tag, input)`，
连续滚轮事件按目标位置累计，内层越界的距离交给父容器。轨道捕获与内容指针事件互斥。
模型在 `receive` 内调用 `view.input(input)`，返回 true 时调用 `scope.refresh()`。
在 `sample_inputs` 内调用 `view.tick(dt)`，仅在结果为 true 时刷新，返回
`view.needs_frame()` 使动画在淡出后停止。布局变化时用 `view.resize(size, content_height)` 更新范围。

## 键盘与语义

在运行前调用 `session.enable_navigation()` 接管 Tab、Shift+Tab 和聚焦按钮的激活键。
保留自定义键盘协议的应用可继续直接处理按键。挂载节点按当前树序遍历，跳过不可见和禁用子树。
用 `Interaction { scope: true }` 限定已进入的焦点范围，用 `focusable: false` 排除纯事件容器。
应用通过 `WidgetEvent.focus_changed` 更新受控字段。`app.semantics()` 按树序返回当前可见节点的快照。

`UiNode.action` 绑定可共享的动作 ID、选中状态、启用状态和快捷键。
快捷键依次匹配焦点路径上的捕获、目标、冒泡处理器，再检查作用域内的窗口快捷键。
第一个匹配的动作消费按键。普通字符保留给输入框。右键通过 `context_menu(tag, point)` 传递逻辑位置。

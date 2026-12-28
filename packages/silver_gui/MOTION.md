# Silver 组件动画

在已有节点上调用 `.motion(...)`，整棵子树共用一个合成层。布局决定尺寸，样式决定外观，动画只描述姿态和过渡。工具栏示例见 `demos/silver/csv_editor/src/editor/layout.fl`。

```flurry
use silver_gui.{Motion, Pose, UiNode, button, theme_ctx}

fn action(title: str, id: u32, index: usize) -> #[theme_ctx] UiNode {
    button { title, binding: id, tag: id, width: 96px, height: 36px }#.motion(
        Motion.new(
            .initial = Pose.new(.y = 6.0f32, .opacity = 0.0f32),
            .hover = Pose.new(.y = -1.5f32, .scale = 1.025f32),
            .press = Pose.new(.scale = 0.95f32),
        ).stagger(index, 0.028f32)
    )
}
```

## 当前契约

- `initial` 从节点第一次在 GPU 上记录时生效。省略它就从 `animate` 开始。`delay` 和 `stagger` 使用秒，错峰延迟为基础延迟加上索引乘间隔。相同挂载的重绘不会重播入场。
- 每个姿态都完整指定 x、y、scale、rotation、opacity。默认值依次为 0、0、1、0、1。平移用逻辑像素，旋转用弧度，缩放和旋转以中心为原点。渲染时透明度限制为 0 到 1，缩放下限为 0。
- 桌面输入按 `tag` 路由。按住时优先使用 `press`，其次取鼠标所在节点的 `hover`，最后回到 `animate`。失焦会清除两种交互状态。建议交互节点使用唯一且稳定的标签。
- `binding` 用于业务更新。在更新阶段调用 `app.animate_to(id, pose)!` 修改静息姿态，下一次提交生效。按压期间更新的静息姿态会在手势结束后显现。重新声明节点时以新的配置为准。
- 默认过渡为 `Transition.spring(320.0f32, 28.0f32)`，分别表示刚度与阻尼。中断后沿用当前位置和速度。定时过渡如 `Transition.tween(0.18f32, Ease.ease_out)` 从当前位置重新计时，另外支持 `linear`、`ease_in` 和 `ease_in_out`。可使用 `Transition.instant` 或 `app.set_reduced_motion(true)` 直接到达目标。后者作用于这套组件动画，现有布局和自定义 Animator 仍独立运行。

## 执行与边界

桌面 Vulkan 路径在目标改变时提交新的显示列表。合成线程在两次提交间独立采样，五个通道写入一个层变换。命中测试读取同一帧的姿态并逐层执行逆变换。透明或缩放至零的节点不参与命中。复用槽位时用代数区分新旧挂载，防止继承旧速度。节点卸载后立即释放槽位，底层存储按峰值复用。

当前软件路径只显示原布局和样式。需要改变兄弟节点几何时仍使用布局轨道，例如 `transition_width`。颜色和其他绘制特效继续通过样式和 `Animator` 更新。

## 后续设计方向

1. 在声明式挂载的稳定键上建立退出生命周期。节点从布局移除时立即解除输入和订阅，保留最后一份绘制快照直到退出完成。同键重新进入时取消回收并接续当前姿态。
2. 以独立的共享元素标识关联两次布局的边界。对不需要重排的移动做合成投影，文本换行和列宽变化交给布局求解器。共享元素跨父级时还需处理裁剪与坐标空间。
3. 用具名变体复用多组姿态，支持子树编排、关键帧和每属性过渡。将时间线编译为合成线程可读的数据，避免跨线程持有应用闭包。
4. 拖拽、惯性和滚动进度共享可中断的值源。将颜色、阴影和模糊作为独立的特效通道，按各自代价决定是否重新绘制。

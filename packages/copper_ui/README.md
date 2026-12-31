# Copper UI

Copper 的声明式终端组件层。它沿用 Silver 的双变参收集协议和主题效应，坐标统一使用半开区间的终端单元格。渲染只写入 `copper_surface.Screen`，输入接收 `copper_input.Event`。程序可直接在内存中构造、渲染和回放，也可由 `copper_tui` 驱动真实终端。国际化复用纯 Flurry 的 `silver_i18n`。

## 一个可交互的布局

```flurry
use copper_input.Event;
use copper_surface.{Screen, Rect}
use copper_ui.{Mount, Theme, button, hbox, label, region, spacer, vbox}
use std.prelude.*;

test document_layout {
    let t = Theme.dark();
    var screen = Screen.new(32usize, 8usize, t.base);
    var ui = Mount.new();
    let tree = vbox {
        hbox {
            label("README.md", t.muted),
            spacer(),
            button { "Save", tag: 3usize },
        },
        region(1usize),
        label { "Normal", tag: 2usize },
    }
    ui.present(screen.ref, Rect.new(0usize, 0usize, 32usize, 8usize), tree, t);
    assert(ui.bounds(1usize).unwrap().h == 6usize);
    ui.cycle(false);
    assert(ui.route(Event { key: .enter }).unwrap() == 3usize);
    assert(ui.bind(2usize, "Saved"));
    ui.repaint(screen.ref);
}
```

- `UiChildren` 收集节点、可选节点及子片段，`show_if` 可省略一个子节点。`WidgetProps` 用编译期字段反射核对属性名称、类型和适用组件。传属性时采用上例的 `button { "Save", tag: 3usize }` 形式。当前 Stage‑1 不接受 `button("Save") { tag: 3usize }` 串联形式。
- `hbox` 和 `vbox` 先分配固定尺寸、自然尺寸与间隔，按 `grow` 比例分配余量。`region` 和 `spacer` 的默认权重是 1。用 `bounds` 取得自绘区域。`grid` 按 `columns` 等分，`panel` 默认绘制边框，`stack` 按声明顺序叠放，可用 `overlay(rect, item)` 指定相对位置。超出父容器的内容裁剪到容器内。
- 每个挂载区中的 `tag` 应唯一。静态结构调用 `present`，动态 `each` 建议用 `try_present`，遇到重复标识会在替换和绘制前返回 `MountErr.DuplicateTag`。换序保留同一标识按钮的焦点。`hit` 逆绘制顺序查找，`route` 处理点击、Tab、Shift-Tab、Enter 和空格。禁用的控件跳过焦点，`modal: true` 屏蔽下方图层。焦点变化或 `resize` 后调用 `repaint`。
- `VirtualWindow.new(total, rows, first)` 约束垂直滚动范围，`reveal(index)` 把选定行滚入视区，`items` 只构建可见节点。可见区间为 `first..end()`。横向及二维定位可分别使用多个窗口。
- `BindingSet<Model, Signal, Message>` 持有挂载和订阅。`text` 注册具名文本投影，`also` 增加触发信号，`on` 为控件注册业务消息。`publish` 合并同一投影的多次通知，`flush` 只执行待处理投影并重绘挂载区，返回已更新的目标数。重建声明时创建新绑定集。当前版本仍为整个挂载区重新布局，终端增量输出交给 `Screen.ansi`。
- `theme_ctx` 与 `locale_ctx` 通过 direct passing 传递，`localized` 从消息目录格式化标签，在 RTL 语言环境中右对齐。该层不做桌面字形重排。现有组件树与绑定集使用默认分配器。

[行为测试](src/tests.fl) 覆盖焦点、键控重排、重复标识、模态层、虚拟列表、消息投影和语言环境。Lava 在 [启动页](../../demos/copper/lava_view/src/dashboard.fl) 和 [状态栏](../../demos/copper/lava_view/src/status.fl) 使用同一布局实现。

```sh
"$S1" test packages/copper_ui --sysroot library -j 4
python3 -B packages/copper_ui/tests/properties.py "$S1"
```

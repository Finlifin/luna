# Silver 示例外观与交互

Copyright (c) 2026 Finlifin · [MPL-2.0](../../../LICENSE)

示例通过两个适配包复用 Silver 的配色和交互。DesktopSession 对可操作控件提供悬停和按下高亮，使用 motion_slot 的控件自行绘制反馈。UiNode.transition_visual 在状态变更时用 160 ms 过渡颜色和偏移，BindingSet.set_reduced_motion 可关闭过渡。

- [style](style/src/lib.fl) 只存放颜色、圆角与弹簧参数。Studio 可以单独引用它。
- [controls](controls/src/lib.fl) 转出 [silver_gui.feedback](../../../packages/silver_gui/src/feedback.fl) 的配色和按压反馈，另外提供示例用的分批入场与短暂变色反馈。自绘工具栏只对填色做动画，命中区域保持原位。
- Gallery、CSV 和 Maya 复用现有的 silver_widgets.EditBuffer。Studio 查找框使用 silver_editor.Editor，保留网格命中和独立历史。终端交互仍由相应会话处理。

## 试用顺序

在本工作树根目录运行各目录的 run.sh。播放器可以传视频路径，SVG 查看器可以传多份 SVG。基准程序的运行方式见 [Silver Bench](../silver_bench/README.md)。

| 候选 | 试用方式 | 观察点 |
| --- | --- | --- |
| A 明暗配色与强调色 | Markdown 切换明暗和色调，再打开 Gallery | 正文、弱化标签、选中态和表面之间的对比度 |
| B 按钮、导航和圆角 | SVG 打开多个文档，在播放器中播放和暂停 | 按钮层级、工具栏密度、当前标签 |
| C 悬停高亮与按压反馈 | 连续按计算器数字键，切换 Gallery 的 Motion | 按下、移出、松开和连续触发时的响应 |
| D 错峰入场、选中和通知反馈 | 打开 CSV，切换单元格和 Inspector。Studio 用 F6 切换焦点 | 反馈持续时间、收放过程中反向操作、静止后停止重绘 |
| E 输入框与编辑快捷键 | 在 Gallery 输入中文。CSV 按 F2 编辑、Shift+Enter 换行。Maya 搜索 loop。Studio 用 Ctrl+F 查找 | 选区覆盖、撤销、重做、草稿与文档的历史隔离 |
| F Markdown 阅读排版 | 对照中英文、代码块和长文档，切换明暗并跨段选择 | 正文 18 px、代码 15 px、最大内容宽度 712 px、内容留白 40 px |

Studio 保留编辑区语法色，Maya 保留模型材质和轴色。Silver Bench 同步了 Qt6、GTK4 和 Silver 的背景与文字颜色，基准负载继续使用线性动画。

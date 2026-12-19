# Silver Widgets

用 `Palette.current()#` 跟随主题，或用 `Palette.from_colors(colors)` 指定配色。`Palette.light()` 和 `Palette.dark()` 给出可复制的视觉参数。用 `metrics` 控制动作按钮尺寸。所有构建器返回 Silver 的普通 UiNode，接受主题上下文。通过 `scope.on` 或显式 tag 绑定动作，按需追加 motion。多目标组件使用连续标签，调用方负责登记互不重叠的范围。

- `checkbox` 支持未选、混合、选中。`radio`、`switch_row`、`chip` 和 `segment` 接受受控状态。
- `segments`、`pager`、`rating` 和 `Bars.plot` 的首个目标是 first_tag，随后以零为起点加上原始数据索引。日历以每月 1 日作为第一个目标。
- `EditBuffer` 提供 UTF-8 码点移动、选择、替换、撤销与重做，默认最多 256 字节，保留 64 次历史。密码模式仅遮蔽显示。宿主将聚焦字段的事件传给 `EditBuffer.input`，由组件处理键盘与剪贴板。支持 Ctrl+A/C/X/V、Ctrl+Z/Y、Ctrl+Shift+Z、按词移动和删除。密码禁止复制和剪切。字号固定，超长内容跟随光标横向滚动。
- `Viewport` 对固定行高的索引区间做裁剪。`items` 仅构建可见行，数据由调用者持有。
- `Month` 支持公历 1 至 9999 年，周一为每周首日。月份偏移越界返回 null。

组件不持有原生窗口和 GPU 设备。Linux 桌面演示见 [Gallery](../../tmp/demos/gallery/)。

## 弹层

用 `Menu.item` 注册共享动作，最后在窗口根节点用 `menu.popup(base, viewport, anchor, dismiss)` 合成。锚点使用内容区的逻辑像素。遮罩和 Escape 都发出 dismiss 对应的动作，受控模型在收到动作后移除弹层。菜单可用方向键和 Enter 操作。示例见 Markdown Viewer 的右键菜单。

`ComboBox.trigger` 与 `choices` 分离构建，便于把候选菜单放到窗口根部。前缀过滤后仍使用原始索引。`Palette.confirm` 提供双按钮模态确认，`Palette.tooltip` 生成允许指针穿透的提示。窗口内浮层受内容区裁剪。

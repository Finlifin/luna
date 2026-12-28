# Silver Widgets

用 `Palette.current()#` 跟随主题，或用 `Palette.from_colors(colors)` 指定配色。`Palette.light()` 和 `Palette.dark()` 给出可复制的视觉参数。用 `metrics` 控制动作按钮尺寸。所有构建器返回 Silver 的普通 UiNode，接受主题上下文。通过 `scope.on` 或显式 tag 绑定动作，按需追加 motion。多目标组件使用连续标签，调用方负责登记互不重叠的范围。

- `checkbox` 支持未选、混合、选中。`radio`、`switch_row`、`chip` 和 `segment` 接受受控状态。
- `segments`、`pager`、`rating` 和 `Bars.plot` 的首个目标是 first_tag，随后以零为起点加上原始数据索引。日历以每月 1 日作为第一个目标。
- `EditBuffer` 提供 字素移动、选择、替换、撤销与重做，可用 .limit 限定字节数，保留 64 次增量历史。Linux 自动加载 libutf8proc.so.3 或 .2，缺失时退回 UTF-8 码点移动。密码模式仅遮蔽显示。宿主将聚焦字段的事件传给 `EditBuffer.input`，由组件处理键盘与剪贴板。支持 Ctrl+A/C/X/V、Ctrl+Z/Y、Ctrl+Shift+Z、按词移动和删除。密码禁止复制和剪切。字号固定，超长内容跟随光标横向滚动。
- `Viewport` 对固定行高的索引区间做裁剪。`items` 仅构建可见行，数据由调用者持有。
- `Month` 支持公历 1 至 9999 年，周一为每周首日。月份偏移越界返回 null。

组件不持有原生窗口和 GPU 设备。Linux 桌面演示见 [Gallery](../../demos/silver/gallery/)。

## 弹层

用 `Menu.item` 注册共享动作，最后在窗口根节点用 `menu.popup(base, viewport, anchor, dismiss)` 合成。锚点使用内容区的逻辑像素。遮罩和 Escape 都发出 dismiss 对应的动作，受控模型在收到动作后移除弹层。菜单可用方向键和 Enter 操作。示例见 Markdown Viewer 的右键菜单。

`ComboBox.trigger` 与 `choices` 分离构建，便于把候选菜单放到窗口根部。前缀过滤后仍使用原始索引。`Palette.confirm` 提供双按钮模态确认，`Palette.tooltip` 生成允许指针穿透的提示。窗口内浮层受内容区裁剪。

## 文本输入

`EditBuffer.new(.multiline)` 配合 `field(..., .height = 140.0f32)` 提供自动换行、换行输入、纵向光标跟随和拖选。上下键按逻辑行移动。多行字段仅排版光标附近的完整段落，点击返回文档绝对字节位置。超长单段仍需完整排版，底层连续字符串的中间插入仍需移动后缀。
启用 `session.enable_navigation()` 后，按 `focus_changed` 切换字段，把事件交给活动字段的 `input`，编辑后调用 `sync_context`。预编辑内容不进入撤销栈，密码不发送周边文本。详见 Gallery 的 Text input 页面。

## 导航和画布

Gallery 的 Navigation 页用 `PageStack` 保存前进和后退历史，用 `Palette.toolbar` 和 `tab_view` 组合当前页。给 `Splitter.input` 和 `panes` 传相同的标签和尺寸，拖动时只更新比例，子树按各自面板裁剪。`Icon` 使用当前字体绘制符号。`Image.rgba` 接收连续 RGBA8，可在软件画布按 contain、cover 或 stretch 缩放绘制。

## 数据视图

`ItemModel` 提供行列数、稳定行键、单元格文本和修订号。变更后应更新修订号，视图通过 `RowMap.stale` 检测并重建投影。平面投影支持包含过滤和稳定的 UTF-8 字节序排序。树投影按前序层级与 `Expansion` 展开。重复键和跳级数据会被拒绝。

`SelectionModel` 用行键保存选择，支持替换、切换和范围。使用 `ItemView.render` 时只构建传入窗口的行，列顺序由 `ColumnHeader` 数组指定。列表、表格、树分别使用 `.list`、`.table` 和 `.tree`。动作标签匹配当前投影中的位置，编辑前用 `map.row(position)` 取源行。CSV Editor 使用 `EditableModel` 保留原有撤销逻辑，直接将虚拟网格槽映射到源表，不为整表建立索引。

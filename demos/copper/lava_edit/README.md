# lava_edit

Copper 版 Lava 的缓冲区编辑器。每个 `Editing` 实例持有一个 `silver_editor.Editor`，
按 `copper_input.Event` 更新选区和持久化文本根。单缓冲区使用 `handle`。
当 `idle()` 为真时，应用层可截获普通模式的命令行和 Leader 前缀。
外部命令修改 `editing.editor` 后调用 `editing.checkpoint()`，写盘成功后调用
`editing.mark_saved()`。分支树通过 `history_parent`、`history_index`、
`history_count` 和 `checkout` 遍历。直接调用底层 Editor 的 `compact`
会使所有旧根失效。

多个缓冲区共享寄存器时，应用持有一个 `RegisterBank.new()`，统一通过
`editing.handle_shared(event, bank.ref)` 派发按键。关闭缓冲区会保留共享的
Vim 寄存器、已录制的宏和 Emacs 剪切环。标记、录制中的按键和 `.` 重复记录
仍留在各自的缓冲区。通过 `bank.yank()` 或 `bank.register_text(name)` 读取共享内容。
用 `bank.copy_text(text)` 导入外部文本，末尾带换行符时按整行粘贴。

## 交互范围

- 按 `i a I A o O` 插入，`R` 覆盖，`v V C-v` 切换字符、整行、矩形选区。
  矩形模式支持 `I A c d y` 和矩形粘贴。用 Escape 提交本次插入并回到普通模式。
- `d c y > < gu gU g~` 支持移动和文本对象。试试 `2d3w`、`ci"`、
  `d2i(`、`viwU`、`ysiw)`、`cs)]`、`ds]`、`gcc`。
  `gcc` 使用 Flurry 的行注释。
- `u`、`C-r` 沿当前分支撤销重做，`g-`、`g+` 切换同一父节点下的其他修订。
  `qa…q` 录制、`@a` 回放、`@@` 重放、`.` 重复修改。单次回放共享
  16 层嵌套和 100000 个按键的上限。
- `C-z` 切换 Emacs 模式。支持 `C-u` 重复计数、`C-Space` 标记、
  `C-f C-b C-n C-p C-a C-e M-b M-f` 移动、`C-k C-w M-w C-y M-y`
  及 60 项剪切环。键名回放可使用 `<M-lt>` 和 `<M-gt>`。
- `search`、`n`、`N` 执行环绕字面搜索。`preview_search` 命中时会移动光标，
  保留上次确认的查询和方向。操作系统剪贴板、跨文档标记、正则搜索和通用多光标
  不在本包中实现。宏只记录进入编辑器的事件，不捕获应用层拦截的命令。

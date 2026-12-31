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
`clip_count()` 和 `clip_name(i)` 用于列出寄存器，`ring_count()` 和 `ring_text(i)`
从最新到最早列出剪切环条目。应用应在 `will_jump(event)` 为真时先保存工作区跳转点，
并在绘制当前窗口时更新 `page_top` 和 `page_rows`。

## 交互范围

- 按 `i a I A o O` 插入，`R` 覆盖，`v V C-v` 切换字符、整行、矩形选区。
  矩形模式支持 `I A c d y` 和矩形粘贴。用 Escape 提交本次插入并回到普通模式。
- `Editing.autopairs` 默认关闭。启用后，普通 Vim 插入模式会补全圆括号、方括号、
  花括号、单双引号和反引号。键入已有的闭合符可直接跳过。空括号中按空格会
  在光标两侧各插入一个空格，退格可成对删除空格或空定界符。粘贴、块插入、
  覆盖和 Emacs 输入保持原样。Rust 文件可同时启用 `Editing.rust_lifetimes`，
  以便输入 `&'a` 和 `<'a>` 时保留单个撇号。
- `ge gE g_` 移动到上个词尾或行尾非空白字符，`H M L` 移动到窗口上中下部。
  `o` 交换选区两端，`gv` 恢复最近选区，`gi` 回到最近插入点。`gJ` 直接合并两行。
  选区内的 `p` 将替换下来的文本存入匿名寄存器，`P` 保留寄存器内容。
- `d c y > < = gu gU g~` 支持移动和文本对象。试试 `2d3w`、`ci"`、
  `d2i(`、`viwU`、`ysiw)`、`cs)]`、`ds]`、`gcc`。
  `ii iI ai aI` 按缩进选择代码块，`=G` 从当前行到文末自动缩进，步长为四列。
  `gcc` 使用 Flurry 的行注释。
- `u`、`C-r` 沿当前分支撤销重做，`g-`、`g+` 切换同一父节点下的其他修订。
  `qa…q` 录制、`@a` 回放、`@@` 重放、`.` 重复修改。单次回放共享
  16 层嵌套和 100000 个按键的上限。`1.` 可将上次修改的外层计数覆盖为 1。
- `C-z` 切换 Emacs 模式。支持 `C-u` 重复计数、`C-Space` 标记、
  `C-f C-b C-n C-p C-a C-e M-b M-f` 移动、`C-k C-w M-w C-y M-y`
  及 60 项剪切环。键名回放可使用 `<M-lt>` 和 `<M-gt>`。
  应用通过 `emacs_command(name, bank.ref)` 转发 `C-x` 命令，包括交换点与标记、
  全选、按行缩窄、恢复全文和键盘宏。退出 Emacs 模式会恢复全文。
  `limits()` 返回当前可编辑的半开字节区间，直接访问底层 Editor 时也应遵守此范围。
- `search`、`n`、`N` 执行环绕字面搜索。`preview_search` 命中时会移动光标，
  保留上次确认的查询和方向。`query_match` 从指定字节开始查找并选中下一处匹配，
  `replace_match` 替换选区并返回下一处搜索起点。全部替换后调用一次 `checkpoint()`。
  搜索分块读取文档，`ignore_case` 和 `smart_case` 对 ASCII 字母生效。
  操作系统剪贴板、跨文档标记、正则搜索和通用多光标
  不在本包中实现。宏只记录进入编辑器的事件，不捕获应用层拦截的命令。

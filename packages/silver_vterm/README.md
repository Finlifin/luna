# silver_vterm

纯 Flurry 流式终端，基于仓库原有 SilverTerm 原型。用 `TermGrid.new(cols, rows, history)` 分配固定容量的环形屏幕，保留一个 `VtParser`，将任意分片的字节交给 `feed_bytes(slice, grid.ref)`。每批解析后通过 `drain_replies` 回写设备应答，使用 `visible_cell` 读取滚动视口。每个终端占用至多 1600 万个单元，主屏与备用屏合计。

实现 VT100 常用光标、滚动区、原点模式、DEC 图形、擦除、报告、SGR 及 xterm 256 色、RGB、备用屏、标题、应用光标、同步输出模式、括号粘贴和 SGR 鼠标。CSI 最多记录 16 项，标题最多取 256 字节，应答队列上限 64 KiB。DCS 内容跳过，OSC 不访问系统剪贴板。支持常见双宽字符和每格一个组合标记，未覆盖全部 Unicode 字素、VT100 自定义制表位、双高行和 xterm 图像扩展。缩放按原行裁剪，不重排历史。进程传输与绘制独立于此包。

运行 `luna test packages/silver_vterm --sysroot library`。

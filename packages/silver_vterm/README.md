# silver_vterm

纯 Flurry 流式终端，基于仓库原有 SilverTerm 原型。用 `TermGrid.new(cols, rows, history)` 分配固定容量的环形屏幕，保留一个 `VtParser`，将任意分片的字节交给 `feed_bytes(slice, grid.ref)`。每批解析后通过 `drain_replies` 回写设备应答，使用 `visible_cell` 读取滚动视口。每个终端占用至多 1600 万个单元，主屏与备用屏合计。

实现 VT100 常用光标、滚动区、原点模式、自定义制表位、换行模式、DEC 图形、擦除、报告、SGR 及 xterm 256 色、RGB、备用屏、标题、应用光标、同步输出模式、括号粘贴和 SGR 鼠标。CSI 最多记录 16 项，标题最多取 256 字节，应答队列上限 64 KiB。DCS 内容跳过，OSC 不访问系统剪贴板。支持常见双宽字符和每格一个组合标记，未覆盖全部 Unicode 字素、VT100 双高行和 xterm 图像扩展。缩放按原行裁剪，不重排历史。可选的 Session 负责本地进程通信，绘制由 silver_grid 提供。

运行 `luna test packages/silver_vterm --sysroot library`。

## 本地进程

Session.open(grid.ref) 在 Linux 上调用 forkpty，在 Windows 上以受限继承句柄和非阻塞输入管道启动系统 cmd.exe，输出经匿名管道返回。Session.send 维护有上限的写队列，pump 每次读取至多 64 KiB，保留短写并把终端响应排入同一输入队列。析构回收子进程。Linux 会同步 PTY 尺寸。Windows 不使用 ConPTY，只支持标准流程序，不模拟旧式 Windows Console API 屏幕缓冲区或控制台事件。解析器接受 UTF-8，旧代码页输出需要工具自身转码。

在仓库根执行 `packages/silver_vterm/native/build.sh /绝对路径/程序目录 [windows]`，让共享库和程序并排放置。Windows 使用 x86-64 的 Zig 交叉编译工具链。独立的 TermGrid 和 VtParser 无需此库。

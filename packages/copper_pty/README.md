# copper_pty

面向 x86-64 Linux 的 Copper 嵌入式终端。通过 Flurry 的 `std.hal.linux` 直接操作
`/dev/ptmx`，使用仓库内 `silver_vterm.TermGrid` 和 `VtParser` 解析 VT 字节流。
不调用 C PTY 接口，不加载 Silver 的终端动态库。需要支持 `TIOCGPTPEER` 的
Linux 内核和可用的 devpts。

- `Shell.open(cols, rows)` 启动 `$SHELL`，环境未指定时使用 `/bin/sh`。
  `Shell.open_in(cols, rows, cwd)` 只改变子进程的工作目录。
  `Shell.open_program(cols, rows, path, .cwd = cwd)` 接受可执行文件的绝对路径。
  启动时同步等待子进程完成终端设置和 exec，失败返回 `PtyErr`。
- `send(event)` 和 `send_text(text)` 写入有界队列。`send_text` 是原始输入，
  调用者决定何时提交回车。队列上限为 1 MiB，超限返回 `PtyErr.QueueFull`。
- 鼠标事件使用相对终端内容区的零起点坐标，先交给 `pointer_event(event, now_ms)`。
  返回值包含是否已处理和可选的复制文本。把未处理的事件交给 `send`。
  拖选按终端单元格计算，双击选择路径或单词，三击选择整行。
  内层程序启用了 SGR 鼠标上报时，按住 Shift 可以在本地选择。
- 定期调用 `poll()` 冲刷输入、接收至多 64 KiB 非阻塞输出并发送 VT 应答。
  返回 true 表示接收了输出，调用方可请求重绘。无可读数据时返回 false。
  每次最多读取 16 次。`backlogged()` 表示已用完本次读取预算，可尽快再次调度。
  `PtyErr.Closed` 表示会话结束。隐藏面板后仍应调用此方法。
- `title()` 返回 VT 当前标题。`directory()` 从 Linux procfs 获取直接子进程的
  当前工作目录。进程已退出或 procfs 不可用时返回空值。
- `resize(cols, rows)` 同步设置 PTY 和网格大小。`draw(screen, rect, style)`
  绘制当前视口。`scroll(lines)` 正数向上，主屏最多保存 2048 行历史。
  `viewport()`、`history_text()` 提供无样式的视口和含历史的完整文本。
  备用屏幕下后者只包含备用屏幕，主屏历史不会混入其中。
- 丢弃 `Shell` 时关闭主端并回收直接子进程。已脱离终端的独立作业由其自身管理。

从仓库根目录使用 Stage-1 运行 `test packages/copper_pty --sysroot library`。
实际 PTY 测试使用 `/bin/sh` 和 `stty`，其余用例直接向 VT 解析器投递字节。

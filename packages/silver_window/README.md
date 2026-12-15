# Silver 原生窗口

导入 `silver_window.native.DesktopWindow` 可单独运行原生窗口。原来的 `silver_desktop` 包重新导出接口。`WindowManager` 仍提供逻辑状态、模拟输入和无窗口测试。原生窗口只由显式的 `DesktopWindow.open` 创建。

从仓库根运行 `packages/silver_window/native/build.sh`，将 `packages/silver_window/target/native/libsilver_window.so` 复制到应用可执行文件的目录。Linux 加载器先检查可执行文件所在目录，再按系统动态库搜索路径查找。生成代码和库只写入 target。依赖 Linux、Wayland 客户端及光标库、xkbcommon、wayland-protocols、wayland-scanner、pkg-config 和 C11 编译器。

1. 使用逻辑尺寸打开窗口。应用持有窗口，Drop 按顺序释放资源。平台层使用 xdg-shell、wl_shm、每窗口独立的连接和至多三块共享缓冲区。
2. 调用 poll_event 排空事件。指针和 resized 都采用物理像素。收到 resized 后重建绘制目标。支持 fractional-scale-v1 和 viewporter，缺失时按合成器支持的整数缩放处理。
3. 有重绘需求且 frame_ready 返回 true 时，按 physical_size 绘制。present_bytes 接收连续 RGBA8，present_xrgb 接收 XRGB8888。窗口不缩放输入。尺寸不匹配、帧回调未到或缓冲区忙时返回 false，保留脏标记。
4. 空闲时调用 wait_event。合成器通知、键盘重复和缓冲区释放均能唤醒。平台层仅在 wl_buffer.release 后重用缓冲区。

当前仅实现 Linux Wayland 共享内存呈现。触控映射第一个触点，输入法提供 text-input-v3 事件。剪贴板复制限 4096 字节，接收最多 65535 字节。尚未支持拖放、完整的输入法上下文同步或客户端标题栏。验证入口见 tmp/demos/calculator。

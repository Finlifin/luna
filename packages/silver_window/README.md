# Silver 原生窗口

导入 `silver_window.native.DesktopWindow` 可单独运行原生窗口。原来的 `silver_desktop` 包重新导出接口。`WindowManager` 仍提供逻辑状态、模拟输入和无窗口测试。原生窗口只由显式的 `DesktopWindow.open` 创建。

从仓库根运行 `packages/silver_window/native/build.sh`，将 `packages/silver_window/target/native/libsilver_window.so` 复制到应用可执行文件的目录。Linux 加载器先检查可执行文件所在目录，再按系统动态库搜索路径查找。生成代码和库只写入 target。依赖 Linux、Wayland 客户端及光标库、xkbcommon、GLib 2、libportal、ATK 及 atk-bridge-2.0、提供 xdg-dialog-v1 及 xdg-foreign-v2 的 wayland-protocols、wayland-scanner、pkg-config 和 C11 编译器。

Linux 读屏支持可通过 `SILVER_ACCESSIBILITY=1` 或 `DesktopWindow.accessibility(true)` 开启。请确保进程允许 ATK 桥接并且可访问 AT-SPI 总线。DesktopSession 在布局后发布可见语义树，支持角色、名称、窗口内边界、焦点、选中和禁用状态，以及按钮等控件的激活。复合按钮默认使用可见子标签，图标按钮应通过 `node.named("Open")` 提供名称。编辑框的名称独立于输入值。尚未实现文本范围和全局屏幕坐标查询。

多窗口应用在同一 UI 线程对每个窗口排空事件并绘制，然后调用 `DesktopWindow.wait_many(windows)` 一次等待。子窗口可用 `set_parent(parent.ref, .modal=true)` 请求模态，缺少相应合成器协议时返回 false，传 null 解除关系。

`choose_file(.open, "Open", .pattern="*.svg")` 通过桌面 Portal 异步选择本地文件。每个窗口同时只显示一个选择器，重复请求合并。支持 .multiple、.folder 和 .save，事件分别交付 open_file、save_file、file_cancelled 或 file_failed。一次多选受窗口事件队列容量限制。UI 线程应拥有 GLib 默认上下文。

1. 使用逻辑尺寸打开窗口。应用持有窗口，Drop 按顺序释放资源。平台层使用 xdg-shell、wl_shm、每窗口独立的连接和至多三块共享缓冲区。
2. 调用 poll_event 排空事件。指针和 resized 都采用物理像素。收到 resized 后重建绘制目标。支持 fractional-scale-v1 和 viewporter，缺失时按合成器支持的整数缩放处理。
3. 有重绘需求且 frame_ready 返回 true 时，按 physical_size 绘制。present_bytes 接收连续 RGBA8，present_xrgb 接收 XRGB8888。窗口不缩放输入。尺寸不匹配、帧回调未到或缓冲区忙时返回 false，保留脏标记。
4. 空闲时调用 wait_event。合成器通知、键盘重复和缓冲区释放均能唤醒。平台层仅在 wl_buffer.release 后重用缓冲区。

当前原生窗口支持 Linux Wayland，呈现路径包括原生 Vulkan、可选 WebGPU 和共享内存。触控映射第一个触点，输入法提供 text-input-v3 事件。文本复制按需分段发送，窗口可同时为八个读者服务。`request_paste()` 返回请求编号，收到匹配的 `clipboard_ready` 后在下次 poll 前用 `event_text()` 读取。接收端的缓冲预算为 256 MiB，超限、内嵌 NUL 或读错误都会拒绝整次传输。兼容接口 `get_clipboard()` 仍会同步等待。`accept_files(true)` 开启 text/uri-list 入站拖放，只接收本机文件。`accept_text(true)` 接收 UTF-8 文本和落点。开启键盘导航时，文本落入编辑框会先更新焦点和插入光标。其余目标通过 `WidgetEvent.drop_text` 读取 `event_text()`。在客户区主键按住时调用 `start_drag(text)` 或 `start_drag(path, .file=true)` 发起复制拖放，完成或取消时接收 `drag_done`。拖出需要 wl_data_device_manager v3，源数据与剪贴板独立。验证入口见 demos/silver/calculator。

### 窗口装饰

例如用 `DesktopWindow.open("Silver", 960u32, 640u32, .decoration = .client)` 打开窗口，再交给 Silver GUI 的 `DesktopSession` 或 `CanvasSurface.run`。更新后需重新运行 `packages/silver_window/native/build.sh` 并把新的 `libsilver_window.so` 放到应用旁。

| WindowDecoration | 请求与回退 |
| --- | --- |
| `.system` | 请求系统装饰，保持已有原生应用的行为。 |
| `.automatic` | 优先系统装饰，合成器要求客户端绘制或缺少装饰协议时使用 Silver。 |
| `.client`（默认） | 优先 Silver，合成器选择系统装饰时撤下 Silver 标题栏。 |
| `.hidden` | 请求客户端装饰并省略 Silver 标题栏，系统仍可强制显示装饰。 |

Silver 标题栏需要 Wayland 子表面支持。标题栏高 36 个逻辑像素，位于内容上方，全屏时隐藏。初始尺寸、`physical_size()`、指针和绘制坐标均相对内容区。合成器指定外部尺寸时扣除标题栏高度。标题栏使用独立的共享内存缓冲区，跟随窗口缩放、主题和焦点，悬停无需重绘文档或画布。

拖动标题栏移动窗口，双击切换最大化，右键请求窗口菜单，拖动四边或四角调整大小。关闭按钮发送普通关闭请求，应用可以取消。原生窗口使用 PangoCairo 绘制独立的默认标题栏。要自行接管绘制，选择 `.client` 或 `.automatic` 后应在排空事件后检查 `caption()`，有返回值时按给出的物理尺寸绘制 RGBA8 并调用 `present_caption`。主题改变时使用 `caption(.refresh = true)`。

### 光标主题

未指定光标环境变量时，支持 cursor-shape-v1 的合成器负责显示系统默认指针。指定 `XCURSOR_THEME` 或 `XCURSOR_SIZE` 时，窗口使用 Wayland 光标库加载主题，尺寸按逻辑像素解释，默认 24。跨屏时重新选择位图，并随缩放同步调整光标热点。合成器不支持 cursor-shape-v1 时也使用本地主题。构建脚本从现有的 wayland-protocols 生成 cursor-shape-v1 和它引用的 tablet-v2 协议代码。

### WebGPU

使用 `SILVER_WEBGPU=1 packages/silver_window/native/build.sh` 构建原生模块。需要 Vulkan 开发文件和 glslc。将生成的 libsilver_window.so、libsilver_webgpu.so 和 libwgpu_native-release.so 放在应用程序旁。Vulkan 和共享内存路径可单独部署 libsilver_window.so。更改窗口 ABI 后重新构建并同步运行库。

默认在 Linux x86_64 上用 pip 下载 SHA-256 锁定的 wgpu 0.33.0 wheel，仅取 webgpu.h、wgpu.h 和 wgpu-native 动态库供编译部署。运行时无 Python 依赖。离线构建可把 SILVER_WGPU_DIR 指向含这三个文件的绝对路径。设置 SILVER_WINDOW_TEST=1 和 SILVER_WEBGPU_TEST=1 可在 Wayland 上检查提交、回调、呈现和中断。

Silver 复用自己的实例、字形图集、图层和 GLSL 片元着色器。WebGPU 通过标准着色器模块加载片元 SPIR-V，用 uniform 代替 Vulkan push constant。WGSL 顶点着色器处理裁剪空间 Y 坐标和实例变换。只接受集显或独显。DMA 导入仍限原生 Vulkan。

### 外部视频帧

事件驱动的视频源使用 [SilverDmaFeed](../silver_draw/native/dma_feed.h)。生产者用 `silver_feed_init` 包装原有的 `SilverDmaSource`，成功后每次发布最新帧或终止状态时调用 `silver_feed_publish`。在启动会话前通过 `unsafe { win.attach_dma_feed(feed) }` 绑定一次，窗口直接监听 feed 的非阻塞 eventfd。每个 feed 对应一个窗口，生产者自行同步 acquire 和发布。等待窗口释放所有在途帧且生产线程退出后调用 `silver_feed_drop`。重建应用时同步更新 libsilver_window.so。

手动驱动的源仍可使用原接口。在启动 DesktopSession 之前调用一次 `unsafe { win.attach_dma_source(source) }`。每个窗口接受一个符合 [SilverDmaSource](../silver_draw/native/dmabuf.h) ABI 的生产者。它及回调所在的动态库必须存活到窗口析构完成。新窗口库增加了 `sw_gpu_dma_source`，重新构建应用时需同步更新其可执行文件旁边的库。

生产者完成写入后发布递增的非零序号。合成线程按在途槽获取只读帧。两个平面分别描述 Y、交错 UV，可共享同一 fd，需提供有效的 DRM modifier、字节偏移与行跨度。支持 NV12 和高位对齐的 P010，每个平面各自对应一个单平面 Vulkan image。可见区域从左上角开始，aspect 为包含像素长宽比的显示宽高比。导入会复制 fd，原 fd 及底层存储归生产者。每个槽在 GPU 栅栏完成后才能换帧和释放引用。关闭时等待设备空闲后释放剩余帧。生产者需允许同一帧存在多个引用。

[Silver GUI](../silver_gui/MOUNTING.md) 的 `scope.surface(change, framebuffer { width: 960px, height: 540px })` 只登记绘制失效。模型在 `sample_inputs` 观察到新序号时发布 change，暂停时可返回 false 停止请求帧。布局、裁剪、圆角和动画跟随普通节点。未挂接来源时保留背景色。导入不支持时返回失败，框架不读回视频像素。

### 右键菜单

用 `win.menu_key("Copy", .char(99u8), .ctrl = true)` 注册按键命令，
用 `win.menu_text("Play / Pause", ' ')` 注册由文本输入驱动的命令。每个窗口至多 24 项，
空标签、无效按键和打开菜单期间的注册返回 false。未注册时保留普通右键事件。
Wayland 使用独立的 xdg_popup。右键打开，单击或方向键加 Enter 选择，Esc 或单击外部关闭。

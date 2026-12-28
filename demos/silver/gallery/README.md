# Silver Gallery

Selection 页的 Intensity、Progress 和右侧细滑条共享同一数值。
`silver_gui.wide_slider` 可拖动，支持方向键、Home 和 End。
`wide_progress` 只读。两者接受普通子节点，可直接放置标签和绑定数值。
`WideTrack` 可选背景色、透明度、刻度分段数和滑条手柄，刻度不限制连续输入。

--mobile 在桌面上打开 416 × 822 的竖屏交互样例。点击卡片切换展开项，拖动目标条或用方向键微调。右上角可重置目标与切换冷暖色，底部卡片切换目标预设。图表与活动记录为示例数据，可与 --cpu、--vulkan 或 --wgpu 组合。

在仓库根目录执行以下命令之一。脚本优先使用 `LUNA` 环境变量指定的编译器，其次查找本工作树和主工作树的 `target/release/luna`。需要
[silver_window](../../../packages/silver_window/) 所列的 Linux Wayland 开发环境。

```sh
demos/silver/gallery/run.sh --mobile
demos/silver/gallery/run.sh --vulkan
demos/silver/gallery/run.sh --wgpu
demos/silver/gallery/run.sh --cpu
```

`--bench` 在 1200 × 800 离屏 CPU 画布上轮换 12 页。跳过一轮预热，输出十轮 `frame 页码 微秒`，包含页面构建、挂载和绘制，不含窗口呈现。

省略参数时自动选择。显式选择 GPU 后端时初始化失败会退出。
--wgpu 构建并加载硬件 WebGPU 模块，首次运行需要 pip 或本地 SILVER_WGPU_DIR。
--cpu 使用仓库的 wgpu_kit 命令编码和 CPU 参考光栅器，经 Wayland SHM 呈现。
组件构建和状态独立于窗口，示例采用固定的
1200 × 800 逻辑画布。其他桌面和移动平台的原生窗口尚未接通。

点击侧栏或用上下键切换示例。右侧调色、切换明暗或开关动效。
输入页支持 Tab 切换、Shift 选择和 Ctrl+A/C/X/V/Z/Y、Ctrl+Shift+Z 以及 Ctrl+方向键按词移动。密码框禁止复制。
列表只构建百万条合成数据中可见的五行。Layout 页切换宽度，Motion 页对比悬停和按下效果。
Copy 复制关键调用片段，完整的组件组合和事件接线见 src/model。

## 性能测量

先用 --wgpu 构建并退出示例，然后运行 `demos/silver/gallery/bench/run.sh`。
需安装 sway、Wayland 客户端开发文件、C 编译器和 Python 3。
性能对比请关闭 GPU 验证层，验证日志中含 Validation Error 时脚本拒绝统计。
默认请求 60 Hz。用 `GALLERY_HZ=240 demos/silver/gallery/bench/run.sh` 请求 240 Hz。检查输出目录下 outputs.json 中的 current_mode 确认实际模式。
默认使用 /dev/dri/renderD128，可通过 WLR_RENDER_DRM_DEVICE 覆盖。
设置 `GALLERY_COMPARE=1` 还会用 grim 和 ImageMagick 对比两张首页截图，忽略左下角设备名。
脚本创建私有运行目录和无头合成器，保留原始记录，打印目录路径。
在该目录可用 `python3 report.py vulkan.log wgpu.log` 重新统计。

- 每个后端独立进程。三态框、页面切换各预热 4 次，采集 40 次。布局展开收起预热 1 次，采集 8 次。
- render 统计合成线程从采样到后端提交返回的墙钟耗时。两条 GPU 路径都包含可能的驱动等待，GPU 执行可异步继续。
- release-present 从窗口接到松键开始，inject-present 从虚拟指针发送松键开始。终点均取下一次按下前的首个 wp_presentation 时间戳。要求同一窗口内有 render 记录。依赖合成器的单调时钟。按数值匹配延迟回传的时间戳，未按帧 ID 追踪像素变化，重复呈现可能低估延迟。
- layout present interval 统计每次松键后 700 ms 内相邻呈现时间差。无头输出不含物理输入设备、屏幕扫描及像素响应。不能据此认定实机刷新率。

在 Wayland 会话内构建 Gallery 后可运行 `python3 demos/silver/gallery/atspi.py`。
此测试使用 PyGObject、Atspi 2.0 和独立的 D-Bus 会话，按名称找到 Buttons，
激活后检查是否出现 Duplicate。测试仅对自己的子进程启用无障碍桥接。

--mobile 顶栏的两个按钮使用 SVG。可传 --icon=/absolute/path/icon.svg 替换重置图标，
从文件加载的彩色图标仍使用原来的动作和无障碍名称。

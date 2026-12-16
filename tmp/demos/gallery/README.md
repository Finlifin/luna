# Silver Gallery

在仓库根目录执行以下命令之一。需要已有的 target/cargo/debug/luna 和
[silver_window](../../../packages/silver_window/) 所列的 Linux Wayland 开发环境。

```sh
tmp/demos/gallery/run.sh --vulkan
tmp/demos/gallery/run.sh --wgpu
```

省略参数时自动选择。显式选择 Vulkan 时初始化失败会退出。
wgpu 路径使用仓库的 wgpu_kit 命令编码和 CPU 参考光栅器，经 Wayland SHM 呈现。
当前没有硬件 WebGPU 设备实现。组件构建和状态独立于窗口，示例采用固定的
1200 × 800 逻辑画布。其他桌面和移动平台的原生窗口尚未接通。

点击侧栏或用上下键切换示例。右侧调色、切换明暗或开关动效。
输入页支持 Tab 切换、Shift 选择和 Ctrl+A/C/V/Z/Y。密码框禁止复制。
列表只构建百万条合成数据中可见的五行。Layout 页切换宽度，Motion 页对比悬停和按下效果。
Copy 复制关键调用片段，完整的组件组合和事件接线见 src/model。

## 性能测量

先构建并退出示例，然后运行 `tmp/demos/gallery/bench/run.sh`。
需安装 sway、Wayland 客户端开发文件、C 编译器和 Python 3。
默认请求 60 Hz。用 `GALLERY_HZ=240 tmp/demos/gallery/bench/run.sh` 请求 240 Hz。检查输出目录下 outputs.json 中的 current_mode 确认实际模式。
默认使用 /dev/dri/renderD128，可通过 WLR_RENDER_DRM_DEVICE 覆盖。
脚本创建私有运行目录和无头合成器，保留原始记录，打印目录路径。
在该目录可用 `python3 report.py vulkan.log wgpu.log` 重新统计。

- 每个后端独立进程。三态框、页面切换各预热 4 次，采集 40 次。布局展开收起预热 1 次，采集 8 次。
- render 统计合成线程从采样到后端提交返回的墙钟耗时。Vulkan 包含可能的驱动等待，GPU 执行可异步继续。CPU 路径包含光栅化。
- release-present 从窗口接到松键开始，inject-present 从虚拟指针发送松键开始。终点均取下一次按下前的首个 wp_presentation 时间戳。要求同一窗口内有 render 记录。依赖合成器的单调时钟。按数值匹配延迟回传的时间戳，未按帧 ID 追踪像素变化，重复呈现可能低估延迟。
- layout present interval 统计每次松键后 700 ms 内相邻呈现时间差。无头输出不含物理输入设备、屏幕扫描及像素响应。不能据此认定实机刷新率。

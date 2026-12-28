# Silver Player

从 Luna 仓库根目录启动。首次不传文件时会用 FFmpeg 生成并缓存 18 秒的无声分形短片。传入本地文件可测试音视频同步。

```sh
demos/silver/player/run.sh
demos/silver/player/run.sh "/path/to/video.mp4"
```

已构建时也可以直接运行 `demos/silver/player/target/luna/player FILE`。脚本使用仓库的 `target/release/luna`，依赖 Linux Wayland、Silver 原生窗口构建工具、Vulkan 1.3、VA-API、FFmpeg 开发库和 libpulse-simple。默认短片需要 ffmpeg 命令和 libx264 编码器。可通过 `SILVER_VA_DEVICE=/dev/dri/renderD128` 指定解码设备，需与 Vulkan 设备兼容。

| 操作 | 键盘或鼠标 |
| --- | --- |
| 暂停、继续、片尾重播 | 空格或点击画面 |
| 定位 | 点击或拖动进度条 |
| 前后跳转 10 秒 | 时间轴未聚焦时按左右方向键 |
| 按比例定位 | 点击时间轴聚焦后，方向键调整 1%，Page Up 和 Page Down 调整 10%，Home 和 End 跳到两端 |
| 回到开头 | Home |
| 静音 | M |
| 退出 | Q、Esc 或关闭窗口 |

## 帧路径

FFmpeg 在独立线程向 VA-API 解码。完成写入后，生产者通过 `vaExportSurfaceHandle` 导出 DRM PRIME 2 的独立 Y、UV 层。最新帧和两个在途槽分别持有引用，跳转时按代次丢弃过期的解码结果。Silver 的 [DMA-BUF 接口](../../../packages/silver_window/README.md) 在 Vulkan 合成线程按平面的 modifier、offset 和 pitch 导入图像。片元着色器按可见区域和显示比例采样。应用没有映射视频像素、转换 CPU RGBA 或上传整帧。解码线程会等待 VA 表面就绪，GPU 仍然需要完成采样与合成。

解码线程按视频 PTS 发布帧，通过 SilverDmaFeed 唤醒 Silver。框架自动刷新 framebuffer，暂停跳转的预览帧、片尾和错误也会唤醒界面。窗口忙时合并通知，恢复后取最新帧。播放期间无需按窗口刷新率轮询解码器。

只支持设备能硬解并导出为 NV12 或 P010 的本地视频。启动日志中的 `Silver DMA-BUF` 表示成功导入。导入失败时退出。P010 按 SDR 处理，无 HDR 色调映射。暂不处理旋转元数据、字幕和多音轨选择。音频单独解码并重采样为 48 kHz 双声道，通过 PulseAudio 或 PipeWire 的 Pulse 兼容服务输出。音频设备不可用时保留视频播放。进度由单调时钟和媒体时间戳驱动，未校准声卡延迟。

## 验证

```sh
target/release/luna test demos/silver/player
demos/silver/player/native/check.sh
VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation demos/silver/player/run.sh
```

`check.sh` 需要可用的 VA-API 设备。它生成测试片，用 ASan 和 UBSan 验证跨帧持有、暂停、跳转、恢复、片尾重播与清理。最后一条命令需要 Vulkan 验证层和 Wayland 会话。

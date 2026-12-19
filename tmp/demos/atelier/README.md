<!-- Copyright (c) 2026 Finlifin -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# Silver Atelier

从工作树根目录启动 Linux 桌面示例。脚本使用当前工作树的 library，
从本树或主树寻找 release 版 luna，也可以用 LUNA 指定编译器。

```sh
tmp/demos/atelier/run.sh
tmp/demos/atelier/run.sh --portrait
tmp/demos/atelier/run.sh --glass --vulkan
```

启动脚本复用本地构建。修改编译器、库或 demo 源文件会自动重建。
更换系统工具链后可以用 `SILVER_REBUILD=1 tmp/demos/atelier/run.sh` 强制重建。
只构建用 `tmp/demos/atelier/build.sh`，可用 `SILVER_ATELIER_OUT` 指定独立输出目录。
构建时通过同文件系统重命名发布产物，已打开的窗口继续使用原文件。
请勿用 cp 直接覆盖运行中进程映射的共享库。

默认窗口为 1040 × 760，可在四页之间切换，右上角的 SVG 按钮重置当前页。
`--portrait` 单独显示 608 × 692 的周报。窗口缩放时内容等比缩放。
所有数据都保存在内存里，退出后重置。审批动作和请求响应仅供演示，不连接外部服务。

| 启动参数 | 操作 |
| --- | --- |
| `--rules` | 添加条件和嵌套组，点击组名折叠，切换 AND/OR。用字段、运算符和值标签编辑条件。切换 Sample 查看匹配分支，拖动 ↕ 调整动作顺序或移到另一分支。 |
| `--tree` | 展开目录，右键新增、重命名或删除。选中请求后切换方法，点击 Run sample 查看模拟响应和延迟历史。 |
| `--glass` | 拖动分析卡片，调节模糊和折射，切换黑白或红土色调。拖动角度尺改变指标，点击箭头切换击球方式和取景。 |
| `--weekly` | 在曲线上拖动或点星期选日。用滚轮和左右箭头翻周，点右上角箭头显示周均值，点下方卡片切换饮水量、步数和睡眠时长。 |

拖动条件左侧的点阵手柄或项目树的行可移动整个分支。靠近行上沿或下沿插入同级，
对准组或文件夹中央移入该节点。拖到列表顶部或底部稍作停留会自动滚动。
不能把节点移进自己的子树。

## 渲染与复用

可追加 `--cpu`、`--vulkan` 或 `--wgpu` 指定后端，追加 `--profile` 打开渲染统计。
可选 WebGPU 构建需要本地 SDK 或由 silver_window 的构建脚本获取指定版本的依赖。

- `silver_widgets.Outline<T>` 与 `Placement` 管理折叠、落点和子树移动，`Rule` 求值嵌套条件。
- 击球分析用 AI 生成的原创网球场图像，`assets/court.r8` 为 1536 × 1024 的单通道灰度图。
  构建脚本会将它放在可执行文件旁，复制程序时请一起带上。独立周报不加载这张图。
  在第一次排版和创建图标之前用 `SilverApp.monochrome` 注册静态图像，生成多级预滤波数据。
  背景与卡片使用同一张图的不同采样区域，`UiNode.monochrome` 可调节色调、模糊和折射。
- `UiNode.glass` 接收 `BackdropFilter`，只采样同一窗口内先画出的内容。
  GPU 表面不允许复制时只显示着色层。CPU 使用不同的模糊核，边缘效果可能略有差异。
- `FillStyle.mesh` 的 `white_grain` 控制白色颗粒强度，`halo` 控制沿轮廓向内衰减的白光，取值均为 0 到 1。
  周报沿贝塞尔曲线按弧长等距布点，用 `UiNode.strokes` 绘制独立圆点。

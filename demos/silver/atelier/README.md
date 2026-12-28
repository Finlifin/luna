<!-- Copyright (c) 2026 Finlifin -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# Silver Atelier

从工作树根目录启动 Linux 桌面示例。脚本使用当前工作树的 library，
从本树或主树寻找 release 版 luna，也可以用 LUNA 指定编译器。

```sh
demos/silver/atelier/run.sh
demos/silver/atelier/run.sh --portrait
demos/silver/atelier/run.sh --glass --vulkan
```

启动脚本复用本地构建。修改编译器、库或 demo 源文件会自动重建。
更换系统工具链后可以用 `SILVER_REBUILD=1 demos/silver/atelier/run.sh` 强制重建。
只构建用 `demos/silver/atelier/build.sh`，可用 `SILVER_ATELIER_OUT` 指定独立输出目录。
构建时通过同文件系统重命名发布产物，已打开的窗口继续使用原文件。
请勿用 cp 直接覆盖运行中进程映射的共享库。

默认窗口为 1040 × 760，可在四页之间切换，右上角的 SVG 按钮重置当前页。
`--portrait` 单独显示 608 × 692 的周报。窗口缩放时内容等比缩放。Project 支持拖动分隔条，逻辑宽度低于 820 时会在目录与详情之间切换。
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

## 公开接口

四页共用 `silver_gui.feedback`、`silver_widgets.compact`、SVG 按钮和 `DesktopSession`。切换标签时只移动高亮块。主题密度可通过 `Theme.with_density` 设置，显式指定的尺寸优先。行内数字可以使用 `tabular`，标题可以设置 `ellipsis`。自定义行可用 `AlignItems.baseline` 对齐，`flow` 负责换行，`stack` 和 `positioned` 负责叠放。

| 页面 | 可复用能力 | 应用负责 |
| --- | --- | --- |
| [Rules](src/lab/rules.fl) | [RuleBuilder、ConditionEditor、InlineSelect、MultiSelect、TagInput](../../../packages/silver_widgets/src/editing.fl)、Outline、ActionRow、ReorderableList | 字段与选项、样例、动作及 ID。多选基于 64 位掩码，每个字段最多 64 项，标签取自选项列表。 |
| [Project](src/lab/project.fl) | [TreeView、TreeRow](../../../packages/silver_widgets/src/tree.fl)、MasterDetail、Splitter、InlineEdit、EditBuffer、Menu、SparkBars | 项目树内容、请求方法和模拟响应。树行用稳定键保留移动过渡，删除再新增时应分配新键。 |
| [Strike analysis](src/lab/glass.fl) | [ImageBackground、GlassPanel、FloatingPanel](../../../packages/silver_gui/src/material.fl)、RulerSlider、MetricGroup、comparison | 背景裁切、击球预设、指标和单位。按图像区域直接采样，拖动只改变面板位置。 |
| [Weekly](src/lab/weekly.fl) | [Sparkline、ChartCursor、FocusMarker](../../../packages/silver_charts/README.md)、WeekPicker、WeekRange、date_range_navigator、MetricCard、Material、Tween | 本地化标签、读数和指标切换。曲线与数值从当前值过渡，开启减少动态效果时跳到目标值。 |

击球分析使用 AI 生成的原创球场图像。构建脚本将 1536 × 1024 的单通道灰度图 `assets/court.r8` 放在可执行文件旁。复制程序时请带上这张图。独立周报不加载球场。在创建图标与字形之前调用 `SilverApp.monochrome` 生成预滤波层。静态背景和面板需要使用同一个坐标系。不给 `GlassPanel.apply` 传背景时使用窗口内的动态背景，GPU 表面不可复制时只显示着色层，CPU 模糊核与 GPU 有差异。

周报用 `Material.ocean`、`sunset` 和 `twilight`。自定义 `MeshGradient` 时可调整白色颗粒强度、颗粒大小、光晕颜色、宽度和衰减。CPU 按需缓存整数尺寸、整数位置且等圆角的无边框材质。每个画布最多 12 项，像素存储总计不超过 16 MiB，单项不超过 4 MiB。未完全覆盖的边缘仍与当前背景合成。

## 测量

在工作树根目录运行以下命令，完成交互后关闭窗口。使用 `--cpu`、`--vulkan` 或 `--wgpu` 指定后端。WebGPU 构建需要本地 SDK 或由 silver_window 构建脚本获取指定版本的依赖。

```sh
SILVER_TRACE=1 demos/silver/atelier/run.sh --weekly --cpu --profile 2> /tmp/atelier-weekly.log
python3 -B demos/silver/atelier/bench/report.py /tmp/atelier-weekly.log
```

统计脚本单列第一次渲染，其余样本按排序后下标 floor((n−1)×p) 取分位数。CPU 统计光栅提交，GPU 统计主机提交耗时。Wayland 支持呈现反馈时，同时给出全部呈现间隔与小于 100 ms 的间隔，后者跳过首次间隔以减少启动影响。呈现间隔包含调度和刷新等待，不能据此推断 GPU 执行时间或输入延迟。

### Linux 回放结果

在 Wayfire 无头桌面、1460 × 940、60 Hz 下，以 1040 × 760 窗口比较改造前保留的 release 构建和本次构建。每页独立启动，等待 0.8 秒后用虚拟指针重复八轮相同操作，事件间隔约 9 ms。Rules 扫过条件并操作菜单，Project 扫过树行、选择请求和点击模拟运行，Strike 拖动卡片并调节两条滑轨，Weekly 在曲线拖动、选日和切换指标。动画会影响实际提交的帧数。

| 页面 | CPU P50，ms | CPU P95，ms | 新版 P99，ms | 渲染样本数 | 结束时 RSS，KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rules | 0.126 → 0.165 | 0.284 → 0.298 | 0.341 | 233 → 233 | 46128 → 46188 |
| Project | 0.960 → 0.938 | 1.385 → 1.355 | 1.458 | 105 → 104 | 46488 → 46664 |
| Strike analysis | 5.702 → 4.326 | 6.828 → 5.731 | 6.742 | 693 → 690 | 47380 → 47708 |
| Weekly | 12.222 → 1.504 | 13.074 → 2.155 | 2.565 | 222 → 307 | 45832 → 46548 |

Rules 和 Project 的开销都较小，短回放时 Project 的中位数也出现过回退。Weekly 首次渲染从 12.928 ms 增至 14.669 ms，首次切换到未缓存材质时仍有 12.853 ms 的单帧。Strike 首次渲染从 24.434 ms 降至 13.757 ms。RSS 取窗口结束前的进程快照，未测峰值或独立显存占用。

RX 9070 XT 上用 Vulkan 另跑三轮四页交互，60 Hz 下活跃呈现间隔 P95 为 16.15–16.17 ms。将桌面设为 2920 × 1880、2 倍缩放、120 Hz 后，Strike 两轮回放的活跃呈现间隔 P95 为 8.154 ms。Weekly 在 1 倍缩放下的 WebGPU 与 Vulkan 初始截图逐像素相同。无头桌面结果只反映本次配置。

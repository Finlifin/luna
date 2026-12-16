# Flurry 多边形建模演示

在 Luna 仓库根目录运行 `tmp/demos/maya/run.sh`。默认使用
`target/release/luna`，可通过 `LUNA` 指定编译器。交互窗口沿用
[Silver Window](../../../packages/silver_window/) 的 Linux Wayland 开发环境。
示例只声明仓库包依赖，窗口后端仍使用系统图形栈及其构建工具。

## 从一条边开始

1. 按 Ctrl+N 清空示例场景，在顶部工具架点 Plane 或通过搜索框创建平面。
2. 在视口按住右键，向上划到 Edge 后松开。按住 Shift，从平面内侧靠近一条边的位置向外拖，就会增加一个四边面。也可以向右上划到 Pull Edge，然后直接左拖。
3. 向左上划到 Loop Cut，点选四边面的一条边，在相连的面上沿中点环切。Ctrl+R 也可启动环切。
4. 向下划到 Face，左键选面，Ctrl+E 挤出。右下是 Extrude，左下是 Inset，左侧是 Vertex，右侧是 Object。
5. Z 撤销，Shift+Z 重做。最多保留 24 步。Ctrl+S 或 Export OBJ 将当前世界坐标下的网格写到 `tmp/demos/maya/target/scene.obj`，再次导出覆盖这个文件。退出不自动保存。

## 工作区

- 顶部搜索框按英文命令子串过滤，回车执行首项。留空时列出新建场景、载入示例和导出。Esc 关闭菜单。
- Alt 配合左、中、右键分别旋转、平移、推拉。滚轮缩放，F 聚焦所选对象，A 重置视角。左侧 3D、XY、YZ、XZ 切换视角。
- Q/W/E/R 选择、移动、旋转、缩放。拖视口手柄约束轴，拖通道数值调整单轴。F8 至 F11 切换对象、点、边、面。Ctrl+D 复制，Delete 删除。4/5/6 切换线框、着色、着色叠线。
- 在底部时间轴按住左键横拖，移出刻度区仍跟随，松开停在对应帧。两侧越界分别停在第 1、120 帧。支持逐帧查看，S 记录所选物体的变换，帧间线性插值。Clear Keys 清除整个场景的关键帧。

## 窗口和缩放

界面按逻辑尺寸布局，文字、网格和拾取缓冲按 Wayland 提供的物理像素绘制。改变窗口尺寸保留当前视角和相对缩放。1280 × 800 是窗口初始请求尺寸。

- 宽度至少 1024 且高度至少 720 个逻辑像素时，两侧面板常驻。更小时，在视口上方点 Outliner 或 Channels 打开抽屉，点外部或按 Esc 关闭。矮窗口中用滚轮查看通道面板底部的工具。
- 工具架每个按钮不足 96 个逻辑像素宽时隐藏文字，悬停显示工具名。低于 760 时分成两行。菜单栏按可用宽度显示，未显示的命令仍可搜索。

## 范围与检查

这是单选的三角面、四边面编辑器。没有 Maya 工程读写、通用布尔、NURBS、UV、绑定、动画播放或完整的 Maya 工具集。OBJ 仅导出几何。删除点或边会移除关联面，保留未引用顶点。拉出内部边可能形成非流形网格。细分为线性细分，单次最多接受 4096 个输入面。

`mesh_kit` 提供索引网格、拓扑和投影。Silver GUI 与 Silver Widgets 渲染 Outliner、通道、颜色选项和工具按钮。Silver Draw 的 mesh 模块通过系统 Vulkan 1.1 计算着色器对每像素 8 个采样点做深度测试，合成颜色并返回拾取编号。投影、分块、线框和界面合成仍在 CPU 上执行。视口左上角显示实际使用的后端。无可用设备时自动走 Flurry 软件路径。

默认构建沿用 Silver 的 glslc、C 编译器和 Vulkan 开发环境。`--cpu`、`--cpu-test`、`--cpu-preview` 可跳过网格着色器构建。`--gpu-test` 和 `--gpu-preview` 要求实际 GPU 提交成功，否则返回 7。

```sh
tmp/demos/maya/run.sh --test
tmp/demos/maya/run.sh --preview
tmp/demos/maya/run.sh --radial
tmp/demos/maya/run.sh --preview 2560 1600 200
tmp/demos/maya/run.sh --smoke
```

`--test` 无窗口执行输入与编辑回归，写出 `target/check.obj`。预览可传物理宽度、高度和缩放百分比。例如上面的 200 表示 2 倍像素密度。`--classic` 保留为 `--preview` 的别名。预览覆盖示例目录下的 `target/preview.ppm`。`--smoke` 创建真实窗口，呈现一帧后退出。

### 连续操作采样

在仓库根目录执行 `tmp/demos/maya/run.sh --profile`，要求有可用 GPU。按顺序运行 1440 × 900 旋转、同尺寸拖动带关键帧的时间轴、2560 × 1600 旋转。每组预热 10 帧，随后向标准错误输出 100 行数据。每行依次为组号（从 0 开始）、输入处理与整帧绘制、视口绘制、网格分块到 GPU 回读、像素合成。耗时单位为纳秒，后两项已包含在视口绘制时间内。无窗口采样不计入 Wayland 提交和显示同步。

# Flurry 多边形建模演示

在 Luna 仓库根目录运行 `tmp/demos/maya/run.sh`。默认使用
`target/release/luna`，可通过 `LUNA` 指定编译器。交互窗口沿用
[Silver Window](../../../packages/silver_window/) 的 Linux Wayland 开发环境。
示例只声明仓库包依赖，窗口后端仍使用系统图形栈及其构建工具。

## 从一条边开始

1. 按 Ctrl+N 清空示例场景，点左侧加号创建 Plane。
2. 在视口按住右键，向上划到 Edge 后松开。按住 Shift，从平面内侧靠近一条边的位置向外拖，就会增加一个四边面。也可以向右上划到 Pull Edge，然后直接左拖。
3. 向左上划到 Loop Cut，点选四边面的一条边，在相连的面上沿中点环切。Ctrl+R 也可启动环切。
4. 向下划到 Face，左键选面，Ctrl+E 挤出。右下是 Extrude，左下是 Inset，左侧是 Vertex，右侧是 Object。
5. Z 撤销，Shift+Z 重做。最多保留 24 步。Ctrl+S 或 Export OBJ 将当前世界坐标下的网格写到 `tmp/demos/maya/target/scene.obj`，再次导出覆盖这个文件。退出不自动保存。

## 工作区

- 顶部搜索框按英文命令子串过滤，回车执行首项。留空时列出新建场景、载入示例和导出。Esc 关闭菜单。
- 右侧双环拖动旋转，Alt 配合左、中、右键分别旋转、平移、推拉。滚轮缩放，F 聚焦所选对象，A 重置视角。3D 和 2D 切换透视和正视图。
- Q/W/E/R 选择、移动、旋转、缩放。拖视口手柄约束轴，拖通道数值调整单轴。F8 至 F11 切换对象、点、边、面。Ctrl+D 复制，Delete 删除。
- 右侧导航打开对象列表或属性和工具面板，点面板外关闭。两枚链环图标分别启动环切和拉边，月亮切换单色预览，勾和叉分别设置关键帧和撤销。底部 PREV/NEXT 切换对象。01/02/03 切换线框、着色、着色叠线。
- 右上角三横线切到经典工作区，左上角 M 返回。经典时间轴支持拖动和逐帧查看，S 记录所选物体的变换，帧间线性插值。Clear Keys 清除整个场景的关键帧。

## 范围与检查

这是单选的三角面、四边面编辑器。没有 Maya 工程读写、通用布尔、NURBS、UV、绑定、动画播放或完整的 Maya 工具集。OBJ 仅导出几何。删除点或边会移除关联面，保留未引用顶点。拉出内部边可能形成非流形网格。细分为线性细分，单次最多接受 4096 个输入面。

`mesh_kit` 提供索引网格、拓扑和投影。Silver GUI 与 Silver Widgets 渲染右侧导航、Outliner、通道、颜色选项和工具按钮。Flurry 软件光栅器负责深度缓冲、拾取、视口及自绘控件。

```sh
tmp/demos/maya/run.sh --test
tmp/demos/maya/run.sh --preview
tmp/demos/maya/run.sh --radial
tmp/demos/maya/run.sh --classic
tmp/demos/maya/run.sh --smoke
```

`--test` 无窗口执行输入与编辑回归，写出 `target/check.obj`。三种预览均覆盖示例目录下的 `target/preview.ppm`。`--smoke` 创建真实窗口，呈现一帧后退出。

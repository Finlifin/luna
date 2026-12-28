<!-- Copyright (c) 2026 Finlifin -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# silver_charts

这个包依赖 silver_gui，面向仪表盘、周报和列表内的小型等距序列。图表生成一个带笔画的 UiNode。调用者负责保管数据、选择状态和动画进度。

- [周报](../../demos/silver/atelier/src/lab/weekly.fl) 用 `Sparkline` 绘制曲线。`size` 是节点大小，`plot` 是节点内的绘图区，给焦点光晕留出空间。`Scale` 将超出范围的值限制在端点，最小值和最大值相同时返回中点。
- 给 `view` 传入数值切片和可选下标。传入 `baseline` 可绘制点状基线和选中点的垂线，`details` 控制普通采样点。空序列没有可选点，单点序列位于绘图区左端。
- 把指针位置转换成节点局部坐标后，以 `chart.cursor(values.len()).nearest(x)` 取得最近的下标。命中和绘制共享同一横轴。输入坐标超出两端时会夹到首尾，空序列或非正步长返回 null。
- `silver_gui.PathStroke` 支持实线、等距圆点和短划线。自行拼接二次曲线时，将上一次 `quad` 返回的相位传给下一段。间距按弧长近似计算。
- [请求详情](../../demos/silver/atelier/src/lab/project.fl) 用 `SparkBars` 显示最近的延迟。柱条按 `gap` 留白并在选中时使用 `highlight`。为零的柱条不绘制。

绘制成本随输入长度和产生的笔画数增长。显示长序列时应先把数据汇总到可见采样点。轴标签、单位、日历和业务统计由调用方提供。

# Ledger

用 Flurry 和 Silver GUI 编写的 CSV 单元格编辑器。需要 Linux Wayland 会话、已构建的 Luna 和 silver_window 的平台开发依赖。在 luna 仓库根目录执行以下命令，任选一条。

```sh
demos/silver/csv_editor/run.sh
demos/silver/csv_editor/run.sh ./orders.csv
demos/silver/csv_editor/run.sh --bench
```

启动脚本在源码和编译器没有更新时复用本地构建。删除源码或切换编译选项后可用 `LEDGER_REBUILD=1 demos/silver/csv_editor/run.sh` 强制构建。

无参数时生成 50,000 行订单，包含首行字段名。第一行和其他行一样可编辑。文件使用 UTF-8、逗号分隔，支持引号、字段内换行和不等长行。只编辑已有单元格。长字段显示光标附近的内容，保留完整值。

| 操作 | 快捷键 |
| --- | --- |
| 选择 | 点击、方向键、Tab。左右移动可查看第六列以后的字段 |
| 翻页、首尾行、跳到指定行 | Page Up / Page Down、Home / End、Ctrl G |
| 修改 | 直接输入替换，Enter、F2 或再点已选单元格保留原值编辑 |
| 草稿 | 左右移动，按住 Shift 扩选，Ctrl A 全选，Ctrl X / C / V 剪切、复制、粘贴 |
| 多行单元格 | Shift Enter 换行，Enter 确认，Esc 取消 |
| 草稿内撤销、重做 | Ctrl Z、Ctrl Y 或 Ctrl Shift Z |
| 复制当前单元格、粘贴文本 | Ctrl C、Ctrl V |
| 撤销、重做已确认的修改 | Ctrl Z、Ctrl Y |
| 另存副本 | Ctrl S 或 Save copy |

保存会先确认草稿，在原文件旁独占创建 orders.csv.edit-1.csv，以此递增。示例保存在启动目录。CSV 重新序列化可能改变引号和换行格式。关闭未保存的窗口会出现提示，再次关闭将放弃修改。

## 实现和验证

- layout.fl 定义组件，styles.fl 定义外观，motion.fl 推进弹簧，effects.fl 采样视觉属性。点击 Inspector 可随时反转侧栏宽度动画，Silver 重新计算列宽和命中区域。
- controller.fl 处理事件，bindings.fl 合并行更新。表格复用 16 × 6 个单元格。滚动刷新可视区域，单格编辑只刷新变化的单元格和关联信息。选中高亮、按压、保存提示沿用 Silver 自绘后端。
- 文件整体读入内存，保存同步执行。数据区和撤销记录会随编辑累积。可见组件数量有界，文件和历史记录的内存开销仍与数据量有关。
- --bench 无需窗口。每组 120 帧，输出 frame、组号、离屏耗时（微秒）。0 为跨页滚动，1 为单格修改，2 为侧栏布局动画，3 为选中高亮。统计不含窗口提交、垂直同步和文件读写。滚动和编辑阶段检查槽位、重建和布局计数保持不变。
- 运行 target/release/luna test demos/silver/csv_editor 可验证布局动画反向与命中、历史分支、CSV 往返、跳行、中文光标、宽表与独占保存。

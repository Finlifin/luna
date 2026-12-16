# Silver 声明式组件的挂载与更新方案

本提案细化 [02 的响应式桥接](02-dsl-and-reactivity-bridge.md)。下文保留原始设计和验收目标。实际接口与差异见[挂载指南](../../packages/silver_gui/MOUNTING.md)。

## 迁移前的接口

计算器已经可以这样写。CSV 的表头、行、单元格和 Inspector 字段也由 repeat 构造。

```flurry
fn keypad(*self) -> #[theme_ctx] UiNode {
    grid {
        width: 440px, height: 466px, grid_cols: COLUMNS.as(u16), gap: 10.0f32,
        repeat(KEY_COUNT, |i| self.key_view(i)#)#,
    }
}
```

迁移前 repeat 立即求值，UiChildren 把结果装进 Vec。组件需要手写 watch、binding、tag、motion_slot 和 apply_dirty。相同数据常常在初次构建和增量更新中各格式化一次。下一步应让框架从同一份声明生成首次挂载和后续更新。

## 建议的调用面

以下为提案伪代码。用普通函数组合子树，局部状态留在拥有它的组件栈上。action 携带业务枚举，由所属组件的事件处理器解释。

```flurry
mount {
    vbox {
        label { content: bind(display, |value| format_number(value)) },
        grid {
            grid_cols: 5u16,
            each(keys, |key| key.id, |key| {
                key_button {
                    title: key.title,
                    on_click: action(key.action),
                    style: key_style(key.role),
                    motion: key_pressure,
                    effect: key_tint,
                }
            }),
        },
        branch(has_history, || history_view(history), || spacer()),
    }
}#
```

CSV 的可视单元格没有独立业务状态。虚拟视口提供槽位和当前数据地址，编辑草稿属于表格组件。选区和文本分别声明依赖。

```flurry
virtual_grid {
    source: sheet,
    viewport: viewport,
    cell: |address| label {
        content: bind(sheet.cell(address), |value| preview(value, 18usize)),
        style: bind(selection.at(address), |selected| cell_style(selected, address)),
        on_click: action(select(address)),
    },
}
```

选区写入只失效旧址和新址。要达到这个成本，selection 需要提供按地址订阅的投影，普通全局信号会唤醒所有依赖者。数据源用稳定记录键区分排序前后的身份，不能用可见槽位做持久记录键。

## 类型和执行边界

| 层次 | Flurry 机制 | Silver 的职责 |
| --- | --- | --- |
| 静态子树 | VariadicCollector、异构 Tuple、inline for | 保留子视图具体类型和位置。挂载后保存相同形状的句柄和绑定。避免为固定子树反复构造 Vec |
| 属性 | ExtendedVariadicCollector、字段反射、inline if | 按组件校验属性名、类型和重复项。区分常量、绑定和事件处理器，错误指向调用点 |
| 状态与绑定 | State、泛型闭包、关联类型 | bind 明确列出输入。初次挂载和增量更新复用同一个投影。多输入同帧变化只运行一次 |
| 挂载 | MountableView 的 MountedState 和 BindingSet | UI 线程分配场景句柄和局部槽。运行时节点地址保留代次，业务事件不暴露内部整数 |
| 上下文 | direct_passing effect | 提供主题、语言和焦点域。主题变更另行通知依赖者，读取上下文本身不会自动订阅 |
| 运行时 | 有界组件栈、作用域清理、Drop | 普通布局节点只持有场景句柄。需要独立事件循环或任务寿命的组件才拥有子栈 |

静态结构在编译期确定，运行时状态、闭包捕获和场景句柄仍按实际生命周期持有。收集器临时存储不能逃出调用。延迟构建器的捕获必须活到分支卸载，可变模型由组件持有，回调发送类型化消息。编译器沿用通用协议，不识别 Silver 名称。

## 子节点数量变化

- 固定重复布局保留 repeat，只有长度变化时才增删尾部。按位置复用适合无状态装饰和键位稳定的键盘。
- branch 接收惰性构建器，未选择分支不求值。分支变化时先取消旧任务并卸载旧子树，再挂载新分支。
- each 以父作用域和稳定键定位。整批验证重复键后才更新。重排保留焦点、动画和任务，属性改变只更新对应条目。键相同但组件类型改变时重新挂载。
- virtual_grid 复用 VirtualGrid 的坐标与失效队列。可见槽重绑时更换数据订阅，旧代次异步结果失效。多次滚动只绑定最终窗口。空集合、尾部空格和不等长行由数据源明确处理。

## 一次编辑怎样落到屏幕

1. 用户确认修改，表格处理类型化消息，数据源发布单元格地址。连续写入同一地址只入队一次。
2. 调度器按组件深度处理更新，在局部依赖表中找到受影响的绑定。局部位集按需分块，超过 64 项不向应用索要额外编号。
3. 文本变化使对应字形失效。固定尺寸单元格只重绘，依赖内容尺寸的父布局向上失效到布局边界。宽度动画走布局，颜色和阴影走绘制，独立变换交给合成线程。
4. UI 线程只提交不可变绘制数据。旧节点卸载时先断开订阅、撤销任务，再回收槽位。新节点拒绝上一代的消息。

## 迁移与验收

1. 先在现有 UiNode 旁提供类型化挂载入口。选计算器显示区做首例，删除手写显示绑定编号与重复格式化。验证绑定一次求值、无关按键零重建、组件卸载后没有回调。
2. 用历史记录验证 branch 和 each。覆盖空列表、插入、移动、重复键拒绝、删除时的任务取消和焦点恢复。
3. 接入 CSV 的 virtual_grid。用 5 万行验证视口内存上界、编辑只更新一个源单元格及显式派生信息、滚动不增加布局次数。测量数据源成本与 GUI 成本时分别计数。
4. 逐步迁移样式、动画和特效。保留手写协程入口用于自定义交互，兼容层在两个示例不再依赖手写补丁后再评估移除。

首版采用显式 bind。任意表达式的隐式依赖发现、自动推导闭包捕获的订阅集合、全量树差异比较均不作为首版前提。

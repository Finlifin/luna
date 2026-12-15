# Silver 样式规则

`Theme` 提供默认值。`StyleSheet` 把选择器和稀疏的 `Appearance` 补丁组合起来。用 `appearance` 传递给 DSL，或在自绘控件里使用同一份解析结果。

```flurry
use silver_gui.{StyleSheet, Appearance};
use silver_gui.style.{Selector, DISABLED, HOVER};

enum Role { primary, secondary }
derive Copy, Clone, Eq for Role;

var sheet = StyleSheet<Role>.new();
let action = Selector<Role>.for_role(Role.primary);
sheet.add(action, Appearance.empty().fill(0x17213au32).rounded(12.0f32));
sheet.add(action.requiring(HOVER).excluding(DISABLED), Appearance.empty().border(0x76edc6u32, 1.0f32));
let look = sheet.resolve(Role.primary, HOVER, Appearance.empty());
```

- 使用 Selector<Role>.any() 匹配任意角色。角色类型由组件定义，满足 Copy 和 Eq 即可。requiring 要求全部状态成立，excluding 要求指定状态均不成立。
- 规则按层、状态条件数、角色是否精确、声明顺序升序应用。每次只覆盖明确给出的属性。显式 DSL 属性最后覆盖。插入时排序，解析时无需分配。
- 在父节点解析结果上调用 inherited() 可显式传递文字颜色和字号。背景、边框和圆角不会传给子级。
- 颜色以 sRGB 0xRRGGBB 编写，转换为 LinearColor 后绘制。字号改变会导致文字重新测量，纯颜色改变仅影响绘制。
- 几何放在 LayoutStyle，时间由 SpringState 推进。特效读取动画采样和布局矩形。控件的按压效果不参与布局计算。
- 分配策略支持运行时 allocator。需要自行恢复内存不足时使用 try_add。

## 组件与动态子节点

组件借用自身数据，用 view 生成拥有内容的子树。下面的列表长度在运行时决定。

```flurry
use silver_gui.{Component, UiNode, button, components, label, theme_ctx, vbox};
use std.prelude.*;

struct Row { id: u32, title: String }

impl Component for Row {
    fn view(*self) -> #[theme_ctx] UiNode {
        button { self.title.as_str(), tag: self.id.*, height: 36px }#
    }
}

fn list(rows: Slice<Row>) -> #[theme_ctx] UiNode {
    vbox { gap: 8.0f32, label { "Items" }#, components(rows)# }
}
```

- 已有组件切片用 components，按序号生成带主题节点用 repeat，无主题构造可用 UiChildren.from_fn。
- 流式或条件生成时用 UiChildren.new()、push 和 append。片段可以和普通节点、show_if 产生的可选节点混排，按声明顺序展开，不增加布局层。
- 数据改变后重新构造视图并调用 render_tree。使用 render_if_dirty 时先标记脏位。数量或结构改变触发整树重建。相同拓扑沿用原有位置更新逻辑，tag 供命中和查询使用。状态应按业务标识保留在模型中。

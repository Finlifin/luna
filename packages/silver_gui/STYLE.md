# Silver 样式规则

`Theme` 提供默认值。`StyleSheet` 把选择器和稀疏的 `Appearance` 补丁组合起来。用 `appearance` 传递给 DSL，或在自绘控件里使用同一份解析结果。

```flurry
use silver_gui.{Appearance, ColorScheme, StyleSheet}
use silver_gui.style.{Selector, DISABLED, HOVER}

enum Role { primary, secondary }
derive Copy, Clone, Eq for Role;

let colors = ColorScheme.new(.dark, .accent = .teal);
var sheet = StyleSheet<Role>.new();
let action = Selector<Role>.for_role(Role.primary);
sheet.add(action, Appearance.empty().fill(colors.surface).ink(colors.ink).rounded(12.0f32));
sheet.add(action.requiring(HOVER).excluding(DISABLED), Appearance.empty().border(colors.accent, 1.0f32));
let look = sheet.resolve(Role.primary, HOVER, Appearance.empty());
```

- 使用 Selector<Role>.any() 匹配任意角色。角色类型由组件定义，满足 Copy 和 Eq 即可。requiring 要求全部状态成立，excluding 要求指定状态均不成立。
- 规则按层、状态条件数、角色是否精确、声明顺序升序应用。每次只覆盖明确给出的属性。显式 DSL 属性最后覆盖。插入时排序，解析时无需分配。
- 在父节点解析结果上调用 inherited() 可显式传递文字颜色和字号。背景、边框和圆角不会传给子级。
- 颜色以 sRGB 0xRRGGBB 编写，转换为 LinearColor 后绘制。字号改变会导致文字重新测量，纯颜色改变仅影响绘制。
- 几何放在 LayoutStyle，时间由 SpringState 推进。特效读取动画采样和布局矩形。控件的按压效果不参与布局计算。
- 分配策略支持运行时 allocator。需要自行恢复内存不足时使用 try_add。

## 主题配色

用 `Theme.from_colors(colors)` 初始化主题。组件通过 `theme_ctx()#.colors()` 读取当前配色。亮暗模式和强调色独立选择，品牌色可用 `.custom(rgb)`。颜色值为 sRGB 0xRRGGBB，框架转换为线性色供绘制使用。

挂载后调用 `scope.set_colors(colors)`，下一次 flush 会先更新主题，再重建绑定视图。需要自行维护主题时，用 `theme.with_colors(colors)` 保留几何参数。显式指定的颜色仍然有效，依赖主题的样式表应在配色变化时重新生成。

背景和前景配对使用，例如 `surface` 与 `ink`、`accent` 与 `on_accent`、`tint` 与 `on_tint`。自定义组合与叠加透明度后需重新检查对比度。

## 按 UTF-8 区间着色

`node.add_ink(start, end, rgb)` 按原文的 UTF-8 字节偏移追加左闭右开区间。按起点升序传入互不重叠的区间。空区间、越界、截断字符、逆序或重叠都会返回 `false`，已接受的区间保持不变。多个规则的优先级由调用方决定。

例如应用可自行依赖 `regex_engine`，用预编译的 `pattern` 匹配 `text`。下面的代码在已有 `theme_ctx` 的组件中执行。

```flurry
var node = label { text, single_line: true }#;
let hits = pattern.ref.find_all(text);
let colors = theme_ctx()#.colors();
for i in 0usize..hits.len() {
    let hit = hits.get(i).unwrap();
    if not hit.is_empty() {
        let _ = node.add_ink(hit.start(), hit.end(), colors.accent);
    }
}
```

Silver 对原文整体排版，按字形簇起始字节选色，保留文字透明度。跨区间的字形不会拆分。换色无需重新计算控件布局。直接更新绑定文本时，内容改变会清空旧区间。主题变化时，在视图中用新配色重新生成区间。Silver 不执行正则匹配，也不提供内置语法规则。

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

## SVG 图标

在应用初始化时调用 SilverApp.load_svg_icon(path, .size = 20u16) 或
SilverApp.svg_icon(source, .size = 20u16)。两者返回当前应用持有的 SvgIcon，
错误经 GuiErr 交付。不要在视图刷新时重复读文件。

在主题作用域中使用 svg_button { icon, "Reset", tag: 8u32 }#。
第二个参数是无障碍名称。按钮沿用普通按钮的焦点、动作和键盘路径。
需要图标加文字的组合行时，用 svg_image(icon) 和 label 放在同一个 hbox 中，
在外层绑定动作和名称。

图标按逻辑像素指定正方形视口，保留 SVG 自身颜色和透明度。每个应用按源文和尺寸去重，
显示比例改变后重新栅格化，CPU 与 GPU 共用 RGBA 图集。当前图标和其他彩色字形共享
256 × 256 的固定页，含一像素间隔，空间不足时报告 FontErr.AtlasFull。
支持范围同 silver_svg。大型插图使用画布，图标接口仅面向小型 UI 资源。

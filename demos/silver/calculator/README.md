# Orbit · Silver GUI 计算器

在 Luna 仓库根目录运行以下命令。使用当前源码编译的 Luna，旧编译器无法解析新版标准库。

```bash
timeout 900 python3 -B development/cargo.py build -p luna
demos/silver/calculator/run.sh
```

需要 Linux Wayland 会话、C 编译器、pkg-config、wayland-scanner、wayland-protocols、wayland-client、wayland-cursor、xkbcommon 及 DejaVu Sans TTF。首次运行请使用上面的脚本，它将平台库安装到计算器可执行文件所在目录。之后可以直接运行 `demos/silver/calculator/target/luna/calculator` 或在仓库根目录执行 `target/release/luna run demos/silver/calculator`。移动时保留同目录的 `libsilver_window.so`。

## 操作

- 连续运算按按键顺序立即结算。输入 `200 + 10 % =` 得到 `220`。乘除中的百分号直接将当前值除以 100。
- 点击 DEG / RAD 切换角度单位，sin、cos 使用当前单位。点击 xʸ 后输入指数，再按等号。
- 点击上方历史数字回填，Ans 取最新结果。MC 清空独立记忆，MR 读取，M+ 和 M− 累加或扣减。AC 保留历史与记忆。退出后清空。
- 点击结果或 COPY 复制显示值。计算使用 f64，显示最多约 13 位有效数字。无实数结果或溢出时显示 Error，输入新数即可继续。

| 键盘 | 操作 |
| --- | --- |
| 数字、点、逗号 | 输入数字或小数点 |
| +、-、*、/、^、% | 加减乘除、乘方、百分比 |
| Enter、=、Backspace、Esc、Delete | 求值、求值、退格、清空、清空 |
| s、c、r、p | 正弦、余弦、平方根、π |
| d、a、x | 角度单位、Ans、复制 |
| t / m / q | 切换深浅主题、开关减少动效、退出 |

## 实现和验证

- model.fl 按 Action 分派计算和快捷键。interaction.fl 保存交互状态。keys.fl 定义 KeyButton 组件和按键表，布局、绘制与输入共享同一份数据。
- layout.fl 的 Orbit 组件包含显示区、动态历史行和按键网格。Silver 负责布局、缩放与命中。
- styles.fl 定义色板和分层选择器。animation.fl 管理弹簧时间，effects.fl 把采样值映射为颜色与几何效果。
- SilverApp.render_component 完成首次挂载。数字、记忆、表达式与复制状态通过 set_label 更新。历史条目和按键通过 patch_binding 更新对应的子树。纯动画帧通过 animate 采样已挂载的视觉属性，按受影响的区域重绘。
- main.fl 实现 DesktopController。Silver 的 DesktopSession 按 watch 分派交互和状态更新，等待 Wayland 帧回调，空闲时阻塞。详见 [Silver 调度说明](../../../packages/silver_gui/SCHEDULING.md)。

```bash
target/release/luna test demos/silver/calculator
SILVER_WINDOW_TEST=1 packages/silver_window/native/build.sh
```

第一条验证计算、交互、动效、命中和主题切换。第二条需要桌面会话和 sanitizer 运行库，会短暂显示原生测试窗口。

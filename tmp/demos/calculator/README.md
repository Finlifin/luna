# Orbit · Silver GUI 计算器

在 Luna 仓库根目录运行以下命令。使用当前源码编译的 Luna，旧编译器无法解析新版标准库。

```bash
timeout 900 python3 -B development/cargo.py build -p luna
tmp/demos/calculator/run.sh
```

需要 Linux Wayland 会话、C 编译器、pkg-config、wayland-scanner、wayland-protocols、wayland-client、wayland-cursor、xkbcommon 及 DejaVu Sans TTF。首次运行请使用上面的脚本，它将平台库安装到计算器可执行文件所在目录。之后可以直接运行 `tmp/demos/calculator/target/luna/calculator` 或在仓库根目录执行 `target/cargo/debug/luna run tmp/demos/calculator`。移动时保留同目录的 `libsilver_window.so`。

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
- layout.fl 挂载 33 键，按窗口等比居中，用相同变换做命中测试。
- styles.fl 定义色板和分层选择器。animation.fl 管理弹簧时间，effects.fl 把采样值映射为颜色与几何效果。
- paint.fl 使用 Silver 的 TrueType 图集和 RasterCanvas，按实际像素绘制。字号不随按压变化。
- main.fl 通过 silver_desktop 使用 silver_window 的 Wayland 帧回调。帧空闲时阻塞等待事件。

```bash
target/cargo/debug/luna test tmp/demos/calculator
SILVER_WINDOW_TEST=1 packages/silver_window/native/build.sh
```

第一条验证计算、交互、动效、命中和主题切换。第二条需要桌面会话和 sanitizer 运行库，会短暂显示原生测试窗口。

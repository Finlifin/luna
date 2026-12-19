# Silver Studio

在仓库根目录运行。默认显示标题栏，传入 `--no-decoration` 可关闭。默认上下分屏，F6 或单击切换焦点。单独启动编辑器时不启动 shell。

```sh
tmp/demos/studio/run.sh
tmp/demos/studio/run.sh --editor packages/silver_editor/src/lib.fl
tmp/demos/studio/run.sh --terminal
tmp/demos/studio/run.sh --wine
tmp/demos/studio/run.sh --wine --terminal
```

脚本使用本工作树的 library 和 release 版 luna，可用 LUNA 指定编译器。
需要 OpenGL 4.3、glslangValidator、C 编译器和 OpenGL 开发头文件。
Linux 使用 Wayland、EGL、FreeType、Fontconfig 及 silver_window 的原生构建依赖。
Wine 在 Wayland 下优先使用原生 Wayland 驱动，若可用则从 wlr-randr 读取统一缩放。多屏比例不一致时可传入 `SILVER_GRID_DPI=134`（约 140%）。可用 `SILVER_WINE_X11=1` 保留 X11 驱动。
Windows x64 从 Linux 用 Zig 交叉编译，运行需要 Wine。只构建时在可选的
`--wine` 后加 `--build-only`。产物在本目录的 target/luna 下，运行时请保留同目录动态库。

## 操作

右键打开当前区域的菜单。点击或用上下键和 Enter 选择，Esc 或点击外部关闭。编辑器保留右键点击处的选区，终端可选择可见文本或跳转至滚动历史两端。

- 编辑器打开已有 UTF-8 文件。Ctrl+S 直接写回文件。缺省的 scratch.fl 仅在内存中编辑。
  有未保存修改时，连续关闭两次才会放弃修改。
- Ctrl+F 输入关键词，Enter 查找，F3 查找下一处。Ctrl+Z / Ctrl+Y 撤销和重做。
  Shift 加方向键或拖动选择，Ctrl+A / C / X / V 全选、复制、剪切和粘贴。
- Ctrl+左右按词移动，加 Shift 扩选。Ctrl+Backspace / Delete 按词删除。
  Ctrl+L 选择整行，Ctrl+D 复制行，Ctrl+Shift+K 删除行。无选区时 Ctrl+C / X 复制或剪切当前行。
  Tab / Shift+Tab 或 Ctrl+] / [ 调整缩进，Ctrl+/ 切换 Flurry 行注释。Esc 取消选择。
- 终端支持滚轮、Shift+PgUp / PgDn 和 Ctrl+Shift+C / V。启用 SGR 鼠标报告的程序可接收鼠标事件。
  Linux 通过 PTY 给 SHELL 发送 Alt+Backspace（ESC、DEL）、Alt+字母及带修饰键的方向键和功能键。
  Windows 本地命令行支持 Alt+Backspace 按空白分词删除。Windows 使用 cmd.exe、标准流管道和本地命令输入行，
  每次提交一行。没有 ConPTY 依赖，也不模拟旧式 Win32 控制台屏幕缓冲区或键盘事件。

## 绘制和验证

CPU 负责文档、协议、排版和字体轮廓提取。GPU 计算着色器生成抗锯齿字形图集，
用实例化绘制合成网格、选区和光标。无软件绘制回退。Windows 当前依赖单个
GDI 字体的 BMP 轮廓，复杂文字塑形、彩色 emoji 及完整 xterm 扩展尚未覆盖。

```sh
tmp/demos/studio/run.sh --self-test
tmp/demos/studio/run.sh --gpu-test
tmp/demos/studio/run.sh --replay
```

三个入口都可在脚本名后插入 `--wine`。分别检查真实子进程收发和编辑历史、
连续两帧字形像素回读，以及分屏输入、撤销、焦点切换和命令提交。正常绘制不回读像素。

Linux 上运行 `tmp/demos/studio/test-fish.sh`，通过真实交互式 Fish 检查 Alt+Backspace 回放后提交的命令。

## 极端文档和输出流

在仓库根目录执行以下命令。前四组可无窗口运行，每组使用独立进程。Linux 报告进程耗时和 wait4 峰值 RSS，包含生成输入和启动开销，小样本的 RSS 可能受 Python 启动器的内存下限影响。内部计时仅在 Linux 输出。

```sh
tmp/demos/studio/run.sh --build-only
python3 tmp/demos/studio/stress.py lines ascii unicode vterm
tmp/demos/studio/target/luna/linux/studio --stress-gpu
tmp/demos/studio/run.sh --wine --stress-gpu
```

- lines 建立 1000 万个非空行，末行无换行。执行 1 万次分散定位和 1000 组插入、撤销、重做、再撤销，检查行数、内容和末屏点击。
- ascii 和 unicode 分别测试单行 100 万 ASCII 和 100 万 Unicode 标量。混合样本含汉字、表情和组合音标。分别计时建树、首次定位末尾、20 组视口跟随与命中及左右移动、10 组编辑与历史操作。
- vterm 向 120×40 终端送入 1000 万行，保留 2048 行滚动历史，检查环形缓冲区换代后新旧数据的交界。计时覆盖解析和网格更新。
- GPU 测试只绘制千万行末屏与百万标量行的尾部视口。检查提交前网格中的行号、正文、组合音标和光标位置，再回读标题字形像素。

构建中间产物在 target/build 下。target/luna/linux 和 target/luna/windows 只放运行所需的程序及项目动态库。

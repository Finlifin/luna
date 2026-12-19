# Silver Studio

在仓库根目录运行。默认上下分屏，F6 或单击切换焦点。单独启动编辑器时不启动 shell。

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
Windows x64 从 Linux 用 Zig 交叉编译，运行需要 Wine。只构建时在可选的
`--wine` 后加 `--build-only`。产物在本目录的 target/luna 下，运行时请保留同目录动态库。

## 操作

- 编辑器打开已有 UTF-8 文件。Ctrl+S 直接写回文件。缺省的 scratch.fl 仅在内存中编辑。
  有未保存修改时，连续关闭两次才会放弃修改。
- Ctrl+F 输入关键词，Enter 查找，F3 查找下一处。Ctrl+Z / Ctrl+Y 撤销和重做。
  Shift 加方向键或拖动选择，Ctrl+A / C / X / V 全选、复制、剪切和粘贴。
- 终端支持滚轮、Shift+PgUp / PgDn 和 Ctrl+Shift+C / V。启用 SGR 鼠标报告的程序可接收鼠标事件。
  Linux 使用 PTY 和 SHELL。Windows 使用 cmd.exe、标准流管道和本地命令输入行，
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

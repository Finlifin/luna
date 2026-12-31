# Copper 版 Lava

这是用 [Copper TUI](../../packages/copper_tui) 和 Flurry 实现的终端版 Lava，目标是 Linux x86-64。编辑器和扩展一起编译成单个 ELF。终端输入、信号、PTY 和文件访问走 Linux 系统调用。默认构建不链接 libc，不需要 GTK、ncurses、外部搜索程序或脚本解释器。编辑核心无需启动子进程。按需使用的终端、语言服务、Git、SFTP 与项目任务会调用各自的本机程序。扩展逻辑静态编译为 Flurry，不需要 Nessa。

## 启动

在 Luna 仓库根目录运行以下命令。构建脚本选择 `target/bootstrap-*/stage1` 中最新的可执行文件，也可通过 `STAGE1` 指定路径。默认使用 TPDE、`-O 0` 和 8 个编译作业，可通过 `JOBS` 调整。

```sh
demos/copper/build.sh
target/copper/lava
target/copper/lava -q demos/copper/lava/src/main.fl
target/copper/lava --workspace ~/app/lava README.md
```

通过 SSH 使用时，Lava 检测到 `SSH_TTY` 或 `SSH_CONNECTION` 就会关闭面板过渡动画和光标整行背景，保留光标、当前行号与语法高亮。慢速终端可用 `LAVA_LOW_BANDWIDTH=1 ./lava` 手动启用，设为 `0` 恢复完整效果。此设置不影响无头回放。

在欢迎页按 `f` 找文件，`g` 全文搜索，`n` 创建缓冲区，`s` 恢复会话，`l` 浏览扩展，`q` 退出。也可以用方向键和回车，或单击一项。打开文档后按 `i` 输入，按 Escape 回到普通模式。用 `:w 文件名` 保存，`:q` 关闭当前视图，`:qa!` 放弃所有未保存内容并退出。

用 `lava .`、`:e 目录`、`:Dirvish`、`:Ex` 或 `:Ranger` 打开三栏目录。在文件上按 `-` 可定位到它的父目录。按 `F` 或 `gf` 输入递归搜索条件，回车确认，`/` 重新过滤，`gd` 定位到选中项的父目录，再按回车打开。也可用 `:DirvishFd src engine` 或 `Space f F`。普通目录仍显示磁盘上的文件，递归搜索、Telescope 文件选择与全文搜索会按搜索根目录及其子目录的 `.gitignore` 跳过匹配项，支持 `!` 例外。

用 `:Dirvish ssh://user@host/path` 打开只读 SFTP 目录。远程预览异步加载，支持 `F`、`gf`、`gd` 和取消。首次直达时左栏显示当前目录，逐层进入后复用上一级列表。远程预览上限为 256 KiB，递归结果上限为 65,536 项。打开文件后用 `:write 本地路径` 保存副本。

工作区默认为当前目录。相对文件名从工作区根目录解析。常规交互退出会保存[工作区会话](lava_session)，包括路径、光标、分屏、标签页、书签、最近文件、配色和 Zen 状态，不保存未写盘的正文。使用 `-q` 或 `-u NONE` 关闭持久化。Copper 使用独立的 XDG 状态目录，保留原版 Lava 的配置和会话文件。

## 查找命令和键位

按 `Space`、`Ctrl-X`、`Ctrl-W`、`Ctrl-H`、`g`、`z`、`[` 或 `]`，which-key 在编辑区内展开独立浮窗，保留底部输入行。组名后显示可用键数。可以继续按键，也可以单击项目。用 Tab、Shift-Tab、PageUp、PageDown 或滚轮翻页，退格返回上一级，Escape 取消。提示会跟随启用的扩展和当前映射变化。

`:` 与 `Alt-X` 从活动目录读取命令、别名、说明和快捷键。候选区最多同时显示 12 行。试试 `Alt-X` 后输入 `tog term`，用 `Ctrl-N/P` 选择、Tab 补全、回车执行。命令参数还可补全子命令、路径、缓冲区、主题、选项和帮助主题。输入 `:Telescope `、`:set ` 或 `:help ` 可直接查看，目录中用 `Ctrl-L` 返回上级。上下键检索历史，命令和搜索各保留最近 100 项。普通搜索支持预览，`Ctrl-G` 取消时恢复先前视图。

## 常用操作

| 操作 | 键位或命令 |
| --- | --- |
| 切换 Vim 和 Emacs 模式 | `Ctrl-Z`，Emacs 下 `Ctrl-Space` 标记，`Ctrl-W` 剪切，`Ctrl-Y` 粘贴 |
| 选区、寄存器与历史 | `v`、`V`、`Ctrl-V`、`yy`、`p`、`u`、`Ctrl-R`、`Space u u` |
| 输入命令与帮助 | `:`、`Alt-X`、`Ctrl-H i`、`:help write`、`:Lazy` |
| 打开文件、切换缓冲区 | `Ctrl-X Ctrl-F`、`Ctrl-X b`、`Space b t` 竖向侧栏 |
| 折叠与跳转 | `za`、`zM`、`zR`、`z1` 至 `z5`、`gs` 搜索、`gS` 选择结构 |
| 多光标与交互替换 | `Space m a` 选中所有匹配，输入后按 Escape。用 `Alt-%` 逐项替换 |
| 编辑目录与选择性替换 | `Space f o` 打开 Oil，`:w` 预览。用 `Space s R` 打开 Spectre，`R` 预览。两者都需再按 `y` 才写入 |
| 界面 | `:set rnu` 相对行号，`Space u c` 色块、`Space u r` 彩虹括号、`Space u l` 状态栏附加信息 |
| 搜索与批量编辑 | `/`、`?`、`n`、`N`、`:%s/old/new/g`、`:MCReplaceAll text` |
| 文件与项目 | `Space f f`、`Space s g`，在结果中按 `Ctrl-Q` 导出 Quickfix，再按回车跳转 |
| 目录、文件树与书签 | `-`、`:Neotree`、`:HarpoonAdd`、`:HarpoonMenu` |
| 分屏、标签、缓冲区 | `Ctrl-W v`、`Ctrl-W s`、`Ctrl-W h/j/k/l`、`:tabnew`、`Space b b`，可拖动分隔线 |
| 预览配色和缓冲区 | `Space s c`、`Space b b`，回车确认，Escape 或 `Ctrl-G` 取消 |
| 代码工具 | `:Aerial`、`:Trouble`、`:TodoQuickfix`、`:Complete`、`:Snippet fn`、`Space j` |
| 终端浮窗、下方、右侧、全屏 | `Ctrl-\`、`:TermSplit`、`:TermVSplit`、`:term`，可追加编号 1 到 9 |
| 终端审阅和复制 | `Ctrl-\ Ctrl-N` 或 F7，`yy` 或选区后 `y` 复制到共享寄存器，`Alt-1` 到 `Alt-9` 切换会话 |

详见[编辑键位](lava_edit)、[窗口和文件保存](lava_windows)、[命令行](lava_prompt)、[选择器](lava_picker)和[代码工具](lava_tools)。传统终端无法区分某些控制键和字节序列，具体约定见 [Copper Input](../../packages/copper_input)。

## 语言服务

打开仓库源码后按 `K` 或 `Space c h` 查看悬浮信息，`gd` 跳转定义，`gr` 查引用，`Space c C` 请求补全，`Space c S` 打开符号列表，`Space c d` 查诊断，`Space c f` 格式化到缓冲区。用 `:w` 保存。通过 `:LspConfig` 查看 19 组预设，`:LspInfo` 查看进程状态，`:LspStop` 停止服务。

首次请求或 `:LspStart` 按需启动服务。Flurry 默认使用 `~/.vscode/flurry/stage1` 和 `~/luna/library`，可以用 `LAVA_STAGE1` 和 `LAVA_SYSROOT` 覆盖。设置 `LAVA_LSP_SERVER` 可直接启动指定的 stdio 可执行文件，不经过 shell，也不解析附加参数。构建脚本的 `STAGE1` 只指定构建和测试所用编译器。

交互模式会在停止输入约 180 毫秒后向服务同步已连接文档的修改，请求前也会同步。一次处理一个前台请求，等待期间可以继续编辑。尚无跨文件重命名和代码操作。

## 编译自己的扩展

[内置目录](lava_core/src/catalog.fl)与[应用扩展](lava/src/extensions.fl)都实现 `lava_core.Plugin`。依赖用 `meta.List<Type>` 声明。编译器展开传递依赖，拒绝依赖环和错误类型。安装时校验名称、别名和按键前缀，运行时可切换已编译扩展的启用状态。

以 `WorkspaceDocs` 为例，`Space h M` 会打开工作区的 README，`:Manual topic` 打开 `docs/topic.md`。修改其处理函数或把自己的扩展类型加入 `registry()`，重新执行 `demos/copper/build.sh` 即可。扩展可以组合已有命令，或通过 `Registrar.host` 声明由 [Flurry 分发器](lava/src/commands.fl)处理的动作。具体接口见[扩展开发示例](lava_core)。

`target/copper/lava list-extensions` 列出依赖关系。编辑器内用 `:Lazy` 打开同一列表，回车启停当前项，`K` 查看帮助。可用 `-u path` 加载纯文本快捷键、别名和启停指令，`check -u path` 校验配置。扩展代码本身始终静态编译。

## 回放与验收

```sh
target/copper/lava -q --headless --keys 'iHello 铜<Escape>' --cols 80 --rows 24
target/copper/lava -q --headless --keys ':Lazy<Return>' --ansi --dump-frame /tmp/lava.ansi
demos/copper/build.sh test
demos/copper/build.sh test --reference ~/app/lava/target/release/lava
demos/copper/build.sh stress --scale regular
demos/copper/build.sh stress --scale soak --timeout 100
demos/copper/build.sh lsp --stress 100
```

无头模式默认输出纯文本帧，`--ansi` 输出真彩色终端序列。回放会实际执行写盘或终端命令，使用可信的按键序列。测试脚本需要 Python 3.11+、readelf、可用的 devpts、Git 和标准 shell 工具。指定原版可执行文件后，[验收程序](tests/accept.py)在独立临时目录中运行两套编辑器，逐字节比对插入、Unicode、移动删除、撤销重做、Emacs 和 CRLF 六组结果。另用真实 PTY 检查输入、鼠标、缩放、差分输出、信号恢复和子进程回收。

## 覆盖范围

Copper 使用 Silver 风格的双变参组件、编译期属性检查、直接传递的主题和语言环境、挂载树、信号绑定、虚拟视口、协程与帧调度。Lava 复用仓库内 Silver 的持久文本和 VT 网格。应用使用保留布局、主题状态、可见行窗口、定时器和池化的拖动协程。[异步控制链](../../packages/copper_runtime/async)是可选包。

[原版 47 项扩展对照表](PLUGINS.md)列出对应的命令、按键和缺口。[插件回放](tests/plugins.py)、[LSP 验收](tests/LSP.md)与[压力测试](tests/STRESS.md)使用独立临时工作区。压力测试记录墙钟时间和峰值常驻内存，并校验输出字节和终端恢复。

文档由 [Silver Editor](../../packages/silver_editor) 使用 [Rope](../../packages/rope) 保存，撤销树保留持久化修订。打开普通 UTF-8 文件时上限为 64 MiB，保存时补齐末尾换行。替换文件不保留 ACL 或扩展属性。终端最多九个会话，同时显示一个。远程文件只能下载后另存到本地。着色和结构检查使用词法扫描，未集成原生 Tree-sitter 或系统剪贴板。

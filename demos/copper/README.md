# Copper 版 Lava

这是用 [Copper TUI](../../packages/copper_tui) 和 Flurry 实现的终端版 Lava，目标是 Linux x86-64。编辑器和扩展一起编译成单个 ELF。终端输入、信号、PTY 和文件访问走 Linux 系统调用。默认构建不链接 libc，不需要 GTK、ncurses、外部搜索程序或脚本解释器。只有打开嵌入式终端时才会启动用户的 shell。

## 启动

在 Luna 仓库根目录运行以下命令。构建脚本选择 `target/bootstrap-*/stage1` 中最新的可执行文件，也可通过 `STAGE1` 指定路径。默认使用 TPDE、`-O 0` 和 8 个编译作业，可通过 `JOBS` 调整。

```sh
demos/copper/build.sh
target/copper/lava
target/copper/lava -q demos/copper/lava/src/main.fl
target/copper/lava --workspace ~/app/lava README.md
```

在欢迎页按 `f` 找文件，`g` 全文搜索，`n` 创建缓冲区，`s` 恢复会话，`l` 浏览扩展，`q` 退出。也可以用方向键和回车，或单击一项。打开文档后按 `i` 输入，按 Escape 回到普通模式。用 `:w 文件名` 保存，`:q` 关闭当前视图，`:qa!` 放弃所有未保存内容并退出。

工作区默认为当前目录。相对文件名从工作区根目录解析。常规交互退出会保存[工作区会话](lava_session)，包括路径、光标、书签、最近文件、配色和 Zen 状态，不保存未写盘的正文。使用 `-q` 或 `-u NONE` 关闭持久化。Copper 使用独立的 XDG 状态目录，保留原版 Lava 的配置和会话文件。

## 常用操作

| 操作 | 键位或命令 |
| --- | --- |
| 切换 Vim 和 Emacs 模式 | `Ctrl-Z`，Emacs 下 `Ctrl-Space` 标记，`Ctrl-W` 剪切，`Ctrl-Y` 粘贴 |
| 选区、寄存器与历史 | `v`、`V`、`Ctrl-V`、`yy`、`p`、`u`、`Ctrl-R`、`Space u` |
| 输入命令与帮助 | `:`、`Alt-X`、`Ctrl-H i`、`:help write`、`:Lazy` |
| 搜索与批量编辑 | `/`、`?`、`n`、`N`、`:%s/old/new/g`、`:MCReplaceAll text` |
| 文件与项目 | `Space f f`、`Space s g`，在结果中按 `Ctrl-Q` 导出 Quickfix，再按回车跳转 |
| 目录、文件树与书签 | `-`、`:Neotree`、`:HarpoonAdd`、`:HarpoonMenu` |
| 分屏、标签、缓冲区 | `Ctrl-W v`、`Ctrl-W s`、`Ctrl-W h/j/k/l`、`:tabnew`、`Space b b`，可拖动分隔线 |
| 预览配色和缓冲区 | `Space s c`、`Space b b`，回车确认，Escape 或 `Ctrl-G` 取消 |
| 代码工具 | `:Aerial`、`:Trouble`、`:TodoQuickfix`、`:Complete`、`:Snippet fn`、`Space j` |
| 终端浮窗、下方、右侧、全屏 | `Ctrl-\`、`:TermSplit`、`:TermVSplit`、`:term`，可追加编号 1 到 9 |
| 终端审阅和复制 | `Ctrl-\ Ctrl-N` 或 F7，`yy` 或选区后 `y` 复制到共享寄存器，`Alt-1` 到 `Alt-9` 切换会话 |

详见[编辑键位](lava_edit)、[窗口和文件保存](lava_windows)、[命令行](lava_prompt)、[选择器](lava_picker)和[代码工具](lava_tools)。传统终端无法区分某些控制键和字节序列，具体约定见 [Copper Input](../../packages/copper_input)。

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
```

无头模式默认输出纯文本帧，`--ansi` 输出真彩色终端序列。回放会实际执行写盘或终端命令，使用可信的按键序列。测试脚本需要 Python 3.11+、readelf、可用的 devpts 和标准 shell 工具。指定原版可执行文件后，[验收程序](tests/accept.py)在独立临时目录中运行两套编辑器，逐字节比对插入、Unicode、移动删除、撤销重做、Emacs 和 CRLF 六组结果。另用真实 PTY 检查输入、鼠标、缩放、差分输出、信号恢复和子进程回收。

## 覆盖范围

Copper 使用 Silver 风格的双变参组件、编译期属性检查、直接传递的主题和语言环境、挂载树、信号绑定、虚拟视口、协程与帧调度。Lava 复用仓库内 Silver 的持久文本和 VT 网格。应用使用保留布局、主题状态、可见行窗口、定时器和池化的拖动协程。[异步控制链](../../packages/copper_runtime/async)是可选包。

当前版本覆盖本地编辑工作流。只读目录浏览、逐行词法着色、词法诊断、当前补丁的差异跳转和一次性批量替换各有边界。尚未覆盖可写 Oil、完整 Git/Magit、LSP、远程编辑、持久多光标和系统剪贴板。终端可以保留九个会话，同一时间显示一个终端区域。文件限普通 UTF-8 文本，打开时检查 64 MiB 上限，保存时统一补齐末尾换行。替换文件不保留 ACL 或扩展属性。

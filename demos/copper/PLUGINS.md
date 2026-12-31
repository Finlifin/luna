# Copper 版 Lava 扩展对照与验收

对照范围是原版 `~/app/lava/extensions/ext_*/src/lib.ns` 的 47 个扩展目录。按目录名排列，第二列给出原版的代表命令或交互，第三列列出 Copper 的实际入口。最后一列列出已知缺口和运行条件。

默认构建有 50 个静态注册项，43 个与原版扩展同名。`vim` 和 `minibuffer` 在核心中实现，`multicursor` 对应 `occurrences`，`treesitter` 的检查与着色入口由 `inspect` 和词法扫描器提供。其余五个注册项为 `lines`、`org`、`quickfix`、`user` 和 `workspace_docs`。同一个原版扩展的功能可能分布在编辑内核、界面组件和命令处理器中。比如 `ext_vim` 的模态输入由编辑内核处理，前缀提示来自命令目录。用 `list-extensions` 查看可启停的注册项，用 `:help` 或 `:Telescope keymaps` 查实际键位。新增扩展的方式见[静态插件示例](lava_core/README.md)，应用入口见[内置目录](lava_core/src/catalog.fl)、[应用扩展](lava/src/extensions.fl)和[命令分发](lava/src/commands.fl)。

## 先验证三个入口

在 Luna 仓库根目录按[构建说明](README.md)生成编辑器。下面的回放分别查看文件前缀、当前文件的符号和按键帮助。预期画面含 `Which-Key`、`Document Symbols`、`*Help*`。

```sh
target/copper/lava list-extensions -q
target/copper/lava -q --headless --keys '<Space>f' demos/copper/lava/src/main.fl
target/copper/lava -q --headless --keys ':Telescope symbols<Return>' demos/copper/lava/src/main.fl
target/copper/lava -q --headless --keys ':help SPC f<Return>' demos/copper/lava/src/main.fl
```

表中 `Space f f` 表示依次按空格、f、f，`Ctrl-W v` 表示先按组合键再按 v。以冒号开头的命令在普通模式输入，回车执行。编辑示例建议在临时工作区运行。文件管理、终端和写盘命令会真实执行。验收跨进程会话保存时请去掉 `-q`。

## A 至 F

| 原版扩展 | 原版入口或功能 | Copper 验收操作与实现 | 覆盖边界 |
| --- | --- | --- | --- |
| 01 · `ext_aerial` | `aerial-toggle`、符号树与面包屑 | 在源码中执行 [`:Aerial`](lava/src/choose.fl) 或 `Space c s`，筛选后回车定位。用 [`:aerial-next-symbol`](lava_tools/src/index.fl) 和 `:aerial-prev-symbol` 前后跳转。 | 当前缓冲区的词法大纲，未提供常驻右侧树或层级面包屑。 |
| 02 · `ext_app` | 应用主循环、事件路由、扩展装配 | 用 [`lava -q`](lava/src/main.fl) 打开欢迎页，检查键盘、鼠标、窗口缩放与[输入路由](lava/src/controller.fl)。用 `--headless --keys` 回放。 | Linux x86-64 终端。扩展用 Flurry 静态编译，`-u` 读取映射指令，原版脚本不参与运行。 |
| 03 · `ext_autopairs` | `:AutopairsToggle`、引号和括号配对 | 在 Vim 插入模式输入 [`(`](lava_edit/src/autopairs.fl) 检查自动补全，输入 `)` 跳过已有闭合符。在空括号间按退格删除一对。用 `:AutopairsToggle` 开关。 | 默认开启。粘贴、块插入、覆盖和 Emacs 输入保持原样。 |
| 04 · `ext_cmp` | 多源补全、候选浮窗 | 在标识符前缀后按 `Ctrl-Space` 或执行 [`:Complete`](lava_tools/src/words.fl)，用方向键和回车选词。可试相对路径和 `:cmp-signature-help`。 | 本地来源含缓冲区词、语言关键字、片段与路径，最多 100 项。签名来自词法扫描。语言服务候选单独走 `:LspComplete`。 |
| 05 · `ext_colorizer` | `colorizer-toggle`、`rainbow-toggle` | 在含 `#fa8072` 和 `rgb(0, 128, 255)` 的文件中用 [`Space u c`](lava_view/src/colorizer.fl) 切换色块，用 `Space u r` 切换嵌套括号配色。 | 色块显示受终端真彩色支持影响。 |
| 06 · `ext_comment` | `gcc`、`gc`、`gbc` | 在不同后缀的文件中试 [`Space /`](lava_tools/src/comment.fl)、`:Comment`、`:comment-toggle-block`，再用 `u` 撤销。 | 按文件类型选择注释语法时使用命令入口。编辑内核的 `gcc` 使用 Flurry 行注释。 |
| 07 · `ext_conform` | `conform-format`、保存自动格式化 | [`:Indent`、`:Outdent`、`:trim`](lava_tools/src/commands.fl) 分别调整缩进、清理行尾。已启动支持格式化的服务时可用 `Space c f` 执行 [`:LspFormat`](lava/src/language.fl)。 | 局部覆盖。没有原版整套离线语言格式化器和按语言配置的保存钩子。 |
| 08 · `ext_diff` | `diff-files`、`diff-buffers`、`do`、`dp` | 打开含多个 `@@` 块的统一补丁，用 [`:DiffNextHunk`](lava_tools/src/index.fl)、`:DiffPrevHunk` 或 `Space g ]`、`Space g [` 检查循环跳转。 | 这里读取已有补丁。双栏同步比较、目录比较、块移植与过滤管道未覆盖。 |
| 09 · `ext_dirvish` | `:Dirvish`、Ranger 三栏文件操作 | [`Space f d`](lava_picker/src/actions.fl) 或 `lava .` 打开目录，`F` / `gf` 递归搜，`gd` 定位父目录，`h/l` 进出、`Tab` 切布局、`/` 过滤、`yy` 复制、`pp` 粘贴、`cw` 改名。 | [文件操作](lava_picker/src/storage.fl)限本地。删除仅允许普通文件和空目录，跨设备移动和强制覆盖不可用，批量失败可能留下已完成的项目。 |
| 10 · `ext_document` | 文档、缓冲区、撤销树与剪切环 | [`:edit`、`:write`、`:wall`](lava_windows/src/files.fl) 读写文件，用 `:buffers` 切换，修改后按 `Space u u` 查看[分支历史](lava_edit/src/editing.fl)。 | 打开普通 UTF-8 文件时上限 64 MiB。保存时保留 CRLF 风格并补末尾换行。历史保存在内存中。 |
| 11 · `ext_emacs` | `C-z`、`C-x`、增量搜索与替换 | [`Ctrl-Z`](lava_edit/src/emacs.fl) 切换模式，`Ctrl-Space` 标记、`Ctrl-W` 剪切、`Ctrl-Y` 粘贴、`Alt-Y` 换条目。`Ctrl-X n n` 缩窄、`Ctrl-X n w` 恢复，[`Alt-%`](lava/src/minibuffer.fl) 逐项替换。 | 缩窄以行为单位。宏只记录进入编辑内核的事件。终端可区分的组合键见 [Copper Input](../../packages/copper_input/README.md)。 |
| 12 · `ext_flash` | `gs` 视口跳转、`gS` 结构选取 | 在可见区域放两行 `needle one`、`needle two`，按 [`gsneedle`](lava/src/flash.fl) 后选择第二个标签。用 `gS` 选择附近结构，Escape 取消。 | 范围限活动窗格。结构选区依赖词法扫描。 |
| 13 · `ext_fold` | `za`、`zo`、`zM`、`zR`、分级折叠 | 在多层结构内用 [`za`](lava_windows/src/folds.fl) 切换折叠，`zM` 全折、`zR` 展开，`z1` 至 `z5` 按层级折叠。试 `:FoldComments`、`:FoldImports` 和单击[折叠栏](lava/src/view.fl)。 | [范围扫描](lava_windows/src/fold_scan.fl)按区域、括号、缩进、标题、注释和导入组判定。没有语法树折叠。 |

## G 至 M

| 原版扩展 | 原版入口或功能 | Copper 验收操作与实现 | 覆盖边界 |
| --- | --- | --- | --- |
| 14 · `ext_git_conflict` | `:GitConflictChooseOurs` 等四种取舍、冲突清单 | 在存在冲突标记的文本中按 `]x`、`[x` 定位，[`Space c o`、`Space c t`、`Space c b`、`Space c 0`](lava_tools/src/conflict.fl) 分别保留本方、对方、双方或清空。 | 支持普通与 diff3 标记，只改当前缓冲区。没有工作区级 `:GitConflictListQf`。 |
| 15 · `ext_gitsigns` | `]c`、`[c`、块预览、暂存、还原与行归属 | 在 Git 仓库保存两处相隔较远的改动，用 [`:Gitsigns`](lava/src/git_tools.fl) 刷新，`]c` 和 `[c` 定位，`Space g P` 预览，`Space g b` 查行归属。`Space g s` 只暂存当前块。 | 依赖本机 Git，缓冲区有未保存改动时拒绝操作。没有单块还原命令。 |
| 16 · `ext_harpoon` | `:HarpoonAdd`、`:HarpoonMenu`、槽位跳转 | `Space h a` 加书签，[`Space h m`](lava/src/choose.fl) 打开菜单，`J/K` 改顺序、`d` 移除。`Space 1` 至 `Space 4` 跳转。用 [`:HarpoonSave`、`:HarpoonLoad`](lava/src/persistence.fl) 交换 JSON。 | 书签保存文件名和位置。未命名缓冲区的书签需要原缓冲区仍然打开。 |
| 17 · `ext_help` | `:Info`、`:help`、`:AproposDocs`、按键反查 | [`Ctrl-H i`](lava_core/src/discover.fl) 查看手册，`:help write` 查命令，`:help SPC f` 查分组，`:help set` 查选项。用 [`Space s H`](lava/src/choose.fl) 搜 Markdown。 | 帮助来自当前注册表及本地文档。没有原版整套源码追踪、变量在线编辑和 Info 历史栈。 |
| 18 · `ext_illuminate` | `illuminate-next-ref`、`illuminate-prev-ref`、同词着色 | 将光标置于重复单词上，按 [`]r` 和 `[r`](lava_tools/src/tokens.fl) 前后跳转。 | 匹配本缓冲区的同名单词，未区分作用域。服务端引用查询另用 `gr`。 |
| 19 · `ext_lazy` | `:Lazy`、`:CheckHealth`、插件依赖和启停 | [`Space l`](lava/src/commands.fl) 打开列表，`K` 查看帮助，回车启停。执行 [`:disable lsp`](lava_core/src/registry.fl)，再按 `Space c` 检查相关提示消失，用 `:enable lsp` 恢复。 | 只管理编译进来的插件。`:CheckHealth` 当前展示同一依赖表，没有原运行时的服务自检。 |
| 20 · `ext_lsp` | 语言服务启停、悬浮、定义、引用、重命名和代码操作 | 对源文件执行 [`:LspStart`](lava/src/language.fl)，用 `gd`、`gr`、`:LspHover`、`:LspSymbols`、`:LspDiagnostics`、`:LspComplete`、`:LspFormat` 验证[结果展示](lava/src/lsp_view.fl)。 | 需要独立的 stdio 语言服务器。未覆盖重命名、代码操作、实现与类型定义查询。可按 [LSP 验收](tests/LSP.md) 核对真实服务器与协议对端。 |
| 21 · `ext_lspconfig` | `:LspConfig`、`:LspCheck`、`:Mason` | 在源码文件中用 [`Space c L`](lava/src/lspconfig.fl) 浏览预设，`:Mason rust` 定位 Rust。查询为空时 `r` 刷新、`i` 复制安装提示。用 `:LspStart rust` 启动。 | 原版 18 项预设加 Flurry。安装命令只供查看和复制。指定 [`LAVA_LSP_SERVER`](lava/src/lspconfig.fl) 后优先使用自定义程序。 |
| 22 · `ext_lualine` | `:LualineToggle`、状态栏分段 | [`Space u l`](lava/src/lualine.fl) 切换附加段，`:LualineRefresh` 读取当前工作区分支。检查选区字节数、扩展数、录制和多光标徽标、编码与换行风格。 | 分支在显式刷新或打开工作区 Magit 时更新。诊断计数取最近一次请求，只在相同文件和修订上展示。没有常驻 Git 监听器。 |
| 23 · `ext_magit` | `magit-status`、差异展开、暂存、提交与分支 | 在临时 Git 仓库按 [`Space g g`](lava/src/git_tools.fl) 查看状态。Tab 展开差异，`s` 暂存所选文件，`u` 取消暂存，`l` 看日志，`b` 列本地分支。 | 操作会修改真实 Git 索引。未提供提交、切换分支或丢弃工作区改动的操作。 |
| 24 · `ext_minibuffer` | `:`、`M-x`、路径与参数补全、历史 | 按 [`Alt-X`](lava/src/minibuffer.fl) 后输入 `tog term`，或在 `:Telescope `、`:set ` 后按 Tab。用 `Ctrl-X Ctrl-F` 选路径，`Ctrl-X b` 预览缓冲区，`Ctrl-G` 取消。 | [候选排序](lava_prompt/src/completion.fl)支持多词匹配。搜索预览按批保留 256 项。命令和搜索历史各保存最近 100 条。 |
| 25 · `ext_multicursor` | `:MCAddNext`、`:MCSelectAll`、上下补光标 | 在含 `alpha alpha alphabet` 的行首按 [`Space m a`](lava_tools/src/multi.fl)，输入 `铜` 可同时改前两个单词。`Space m j` 向下增光标，`Space m k` 向上增光标，Escape 清除。 | 支持同步文本输入、`:MCInsert` 和 `:MCReplaceAll`。主选区或修订变化会令旧范围失效，普通 Vim 操作符没有全部扩展到多光标。 |

## N 至 S

| 原版扩展 | 原版入口或功能 | Copper 验收操作与实现 | 覆盖边界 |
| --- | --- | --- | --- |
| 26 · `ext_neotree` | `neotree-toggle`、聚焦与定位 | [`Space n t`](lava_picker/src/keys.fl) 切换侧栏，`Space n f` 聚焦，`Space n r` 展开到当前文件。树中 `H` 显示隐藏项，`a/r/d` 创建、重命名、请求删除。 | 目录树受[本地文件操作限制](lava_picker/README.md)，未逐项显示 Git 状态标记。 |
| 27 · `ext_noice` | `:Notify`、`:Notifications`、`:NoiceLast`、`:NoiceDismiss` | 发出 [`:Notify warn 注意`](lava/src/noice.fl)，用 `Space n d` 收起，`Space n l` 重新显示，`Space s n` 查历史。`:NoiceToggle` 切换保存和换主题的通知。 | 最多同时显示 5 张通知卡片，内存保留最近 200 条。 |
| 28 · `ext_oil` | `oil-open-parent`，像编辑文本一样改目录并用 `:w` 应用 | [`Space f o`](lava/src/oil.fl) 打开父目录，或 `:Oil 目录`。编辑条目名称，`:w` 后用 `j/k` 查看计划，`y` 确认、`n` 取消。 | 支持本地单目录、复制、互换改名与嵌套创建。拒绝覆盖、穿越软链接、删除非空目录和改动已打开的文件。失败时尝试回退。 |
| 29 · `ext_overseer` | `:OverseerRun`、`:OverseerRerun`、`:Overseer` | 用 [`Space r t`](lava/src/overseer.fl) 选任务，确认命令后按 `y` 执行。`Space r o` 查看输出，`Space r l` 重跑，`:OverseerQuickfix` 提取诊断。 | 依赖工作区构建工具和 shell。发现阶段只读取清单，无头回放不能确认执行。 |
| 30 · `ext_persistence` | `:Dashboard`、`:SessionSave`、`:SessionRestore`、`:SessionDelete` | 打开两份文件并分屏，按 [`Space q s`](lava/src/persistence.fl) 保存，重启后 `Space q l` 恢复。用 [`:SessionSave 路径`](lava_session/src/legacy.fl) 交换原版会话。 | 本地快照含布局、光标、书签、主题和最近文件，不含未写盘的文本。原版 `LAVA_SESSION_V1` 只交换共同字段。 |
| 31 · `ext_remote` | `:RemoteConnect`、`:RemoteBrowse`、远程编辑、搜索、转发和部署 | [`:RemoteStatus`](lava/src/remote.fl) 或 `Space S i` 查看面板。用 `:RemoteProfiles 路径` 读取每行形如 `标签 ssh://user@host:port/dir` 的配置，`:RemoteConnect`、`:RemoteBrowse` 和 `:RemoteOpen` 访问。 | 依赖本地 OpenSSH SFTP。下载的副本可编辑，须用 `:write 本地路径` 另存。支持只读三栏、异步预览和递归文件名检索，不支持远端写入、转发或部署。验收只用本地模拟服务。 |
| 32 · `ext_render` | 主题、语法着色、分屏、选区和按键提示 | [`Space s c`](lava_view/src/palette.fl) 预览配色，Escape 取消。按 Space 查看[分组键位](lava_view/src/which.fl)，Tab 翻页，退格返回上层。`:set relativenumber` 切换相对行号。 | [终端合成](lava/src/view.fl)按字符单元、显示宽度和可用行列布局。字体、透明度和像素坐标不沿用 GTK。 |
| 33 · `ext_snippets` | 片段触发与字段跳转 | 在 `.fl` 文件中执行 [`:Snippet fn`](lava_tools/src/snips.fl)，Tab 和 Shift-Tab 来回切换字段。`:Snippets` 列出当前语言模板。 | 内置模板按文件扩展名选择。重名字段各自编辑，改动当前字段之外的内容会结束会话。 |
| 34 · `ext_spectre` | `spectre-open`、逐项预览和选择性跨文件替换 | [`Space s R`](lava/src/spectre.fl) 或 `:Spectre 关键词` 搜索，`r` 输入替换文本，`x` 勾选单项，`R` 预览后用 `y` 确认。 | 仅本地 UTF-8 字面量，单文件 2 MiB、快照 32 MiB、最多 4096 项命中。拒绝过期快照与脏缓冲区。逐文件交换，失败时逆序回退，不能保证断电时跨文件原子性。 |
| 35 · `ext_surround` | `ys`、`cs`、`ds` 与选区包裹 | 将光标置于单词上，依次试 [`ysiw)`、`cs)]`、`ds]`](lava_edit/src/pairs.fl)。也能使用 [`:Surround )`、`:SurroundChange )]`、`:SurroundDelete ]`](lava_tools/src/surround.fl)。 | 围绕分隔符和选区操作，未覆盖原版全部 HTML 标签交互。 |

## T 至 Z

| 原版扩展 | 原版入口或功能 | Copper 验收操作与实现 | 覆盖边界 |
| --- | --- | --- | --- |
| 36 · `ext_tablist` | `:tablist`、左侧标签和缓冲区列表 | 打开多个文件并新建标签，按 [`Space b t`](lava/src/tablist.fl) 或 `Space t l` 打开侧栏，滚轮浏览，单击切换。用 `:tablist close` 关闭。 | 单个标签时只列缓冲区。侧栏与[顶部标签条](lava_view/src/tabs_view.fl)的显示规则独立。 |
| 37 · `ext_telescope` | `:Telescope` 文件、文本、符号、文档、命令等选择器 | [`Space f f`](lava/src/choose.fl) 找文件，`Space s g` 查项目文本，用 `Ctrl-Q` 导出 Quickfix，`]q` 和 `[q` 跳转。`Space s r` 恢复选择器，`:Telescope builtin` 查看入口。 | [文件扫描](lava_picker/README.md)按页读取并应用嵌套 `.gitignore`。全文搜索按字面匹配，跳过超过 1 MiB 的文件，最多返回 4,096 条命中。 |
| 38 · `ext_todo_comments` | `:TodoQuickfix`、`:TodoTrouble`、任务标记和跳转 | 在有 TODO、FIXME 和 HACK 标记的文件内按 [`Space s t`](lava_tools/src/index.fl) 或执行 `:TodoQuickfix` 查看列表，`:todo-next` 和 `:todo-prev` 跳转。 | 只扫描当前文档。`]t` 和 `[t` 留给终端会话切换。 |
| 39 · `ext_toggleterm` | `:ToggleTerm`、`:TermSplit`、`:TermVSplit`、`:term`、发送文本与回看 | 按 [`Space t f`](lava/src/terminals.fl)、`Space t h`、`Space t v`、`Space t t` 试浮窗、底部、右侧和全屏。`Alt-1` 至 `Alt-9` 切换会话，`F7` 回看，`yy` 复制行。 | 使用 Linux PTY 和本机 shell。会话可保持运行，一次显示一个终端，没有原版的回退解释器。 |
| 40 · `ext_tools` | 目录、搜索、编译、Shell、Org 和 Markdown 工具 | `Ctrl-X d` 浏览目录。[`:occur TODO`、`:multi-occur TODO`、`:project-search TODO`](lava/src/power.fl) 分别查当前、已打开和项目文件，`:quickfix-filter` 过滤。用 [`:org-todo`](lava_tools/src/index.fl) 切换任务状态。 | 文本搜索按字面匹配。构建与 Shell 分别见 29、39，未覆盖 Markdown 预览和 Nessa 求值。 |
| 41 · `ext_treesitter` | `:TSHighlightToggle`、`:TSInspect`、`:TSNode`、`:TSStatus` | 执行 `:TSStatus` 查看后端，按 [`Space u T`](lava_view/src/syntax.fl) 切换着色，[`Space u I`](lava_tools/src/index.fl) 查看光标下的词法单元。 | 使用本地词法分析。没有加载 Tree-sitter 解析器，检查结果不含真实语法树。 |
| 42 · `ext_treesj` | `:TSJToggle`、`:TSJSplit`、`:TSJJoin`、数值增减和移动行 | 在 `f(a, b, g(c, d))` 内按 [`Space j`](lava_tools/src/structure.fl) 拆分或合并。用 [`Space +`、`Space -`](lava_tools/src/tokens.fl) 修改数值或成对关键字，`Alt-j`、`Alt-k` 移动行。 | 词法扫描处理括号嵌套、引号和分隔符，遇到带注释的结构会保守拒绝。 |
| 43 · `ext_trouble` | `:TroubleToggle`、跨文件诊断列表 | 在含不配对括号、尾随空白或冲突标记的文件中按 [`Space x x`](lava_tools/src/index.fl) 或输入 `:Trouble`，用 `]d` 和 `[d` 定位问题。 | 本地检查只覆盖当前文档。`:LspDiagnostics` 和 Quickfix 各自展示结果，没有合并成工作区诊断树。 |
| 44 · `ext_vim` | 模态编辑、操作符、文本对象、寄存器与宏 | 试 [`ci"`、`2d3w`、`u`、`Ctrl-R`、`.`](lava_edit/src/vim.fl)，用 `v`、`V`、`Ctrl-V` 选区。`qa` 开始录制，`q` 停止，`@a` 重放。用 [`:registers`](lava_edit/src/register.fl) 和 `:marks` 检查。 | 寄存器在应用内部共享。未提供系统剪贴板和跨文档标记。普通搜索与 `:%s` 替换使用不同的匹配规则。 |
| 45 · `ext_window` | `:split`、`:vsplit`、窗口聚焦与标签管理 | [`Ctrl-W v`](lava_windows/src/workspace.fl) 分屏，`Ctrl-W h/j/k/l` 切换焦点，拖动分隔线，`Ctrl-W =` 均分。试 `:tabnew`、`:tabmove 0`、`:tabonly`。 | 同一缓冲区可有多个视图。关闭视图后修改可留在隐藏缓冲区，退出应用时仍会检查未保存修改。 |
| 46 · `ext_yanky` | `:YankyRingHistory`、循环粘贴、固定与删除记录 | 复制不同的行后按 [`Space p`](lava/src/commands.fl) 或执行 `:YankyHistory`，选中历史项回车粘贴。切到 [Emacs 模式](lava_edit/src/emacs.fl) 试 `Ctrl-Y` 后按 `Alt-Y`。 | 选择器显示首行与长度。未覆盖原版的固定、删除和全部循环粘贴键位。 |
| 47 · `ext_zen` | `:ZenMode [width]`、`:Twilight`、`:ZenNarrow` | 在宽于 90 列的终端打开多个文件，按 [`Space z`](lava/src/view.fl) 居中编辑区并隐藏顶部标签条，再按一次恢复。 | 文本区目标宽度固定为 90 列。没有自定义宽度、上下文淡化和专用缩窄命令。 |

## 回归入口

[验收脚本](tests/accept.py)包含与原版比较写盘结果的用例和仅运行 Copper 的交互回放。[插件回放](tests/plugins.py)检查配对、折叠、浮窗、Git 索引等行为。语言服务另见 [LSP 检查](tests/LSP.md)，长文件与连续操作另见[压力测试](tests/STRESS.md)。表中列出的是逐项验收入口，自动回放只覆盖其中一部分。

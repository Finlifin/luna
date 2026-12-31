# Copper Lava 的 LSP 验收

在 Linux x86-64 上，用 Python 3.11 或更新版本从 Luna 仓库根目录运行。先按 [Copper 构建说明](../README.md) 生成编辑器。测试直接启动编译出的编辑器，无需安装 Python 包。

```sh
python3 -B demos/copper/tests/lsp.py --bin target/copper/lava \
    --stage1 target/bootstrap-28df3b8bc/stage1 --sysroot library
```

如果仓库里只有一个 `target/bootstrap-*/stage1`，可以省略 `--stage1`。也可以设置 `LAVA_STAGE1`。测试默认运行两组用例，可按类名或方法名单独执行。

```sh
python3 -B demos/copper/tests/lsp.py Real
python3 -B demos/copper/tests/lsp.py Peer
python3 -B demos/copper/tests/lsp.py --stress 100 Real.test_many_requests Peer.test_many_edits
python3 -B demos/copper/tests/lsp.py Peer.test_input_during_request
```

## 真实语言服务

`Real` 通过 `LAVA_STAGE1` 和 `LAVA_SYSROOT` 指定可执行文件和内置包目录。Lava 自己启动 `stage1 serve lsp --stdio`。每个用例在临时工作区生成 Flurry 源文件，把按键发给编辑器，检查最终画面、光标位置或落盘字节。

- 在函数调用处检查悬浮说明的验证信息、定义跳转、引用列表和文档符号跳转。对不完整的调用 `co(41i32)` 选择候选 `copper_answer`，保存后逐字核对源码。
- 分别在磁盘与未保存缓冲区制造运算符空格错误，检查诊断消息。格式化先改缓冲区，执行 `:w` 后才改变文件。
- `Real.test_many_requests` 默认生成 101 个函数，每个函数调用前一个函数。从最后一行连续执行 100 次 `:LspDefinition`，每次都必须命中，光标才能回到第 1 行第 8 列。输出的墙钟时间包含冷启动、语义分析、按键回放和进程退出。

## 可控的协议对端

`Peer` 使用 `LAVA_LSP_SERVER` 指向临时生成的独立进程。双方在标准输入输出上交换带 `Content-Length` 的 JSON-RPC 2.0 消息。测试逐条核对进程、请求和通知，包括初始化、重启、保存、关闭与退出。

- 文件名带中文、空格、百分号和井号。正文含非 BMP 字符，检查 UTF-16 坐标、跨文件定义、全量及增量同步、多段格式化、单次撤销和重叠编辑的整体拒绝。
- 在请求中途插入配置请求、过期诊断和无关响应。检查服务端报错后的继续使用、启动失败、协议坐标编码不兼容、截断消息和无响应超时。
- 在伪终端里让服务端暂缓回复。等待服务端确实收到悬浮请求后，发送移动按键，验证回复到达前画面已更新，并检查退出后终端属性恢复。
- `Peer.test_many_edits` 默认在同一进程里交替插入和删除 100 次，每次都请求悬浮说明，检查文档版本、完整内容、事件顺序和请求 ID。

`--stress` 同时控制两组压力用例的步数。较大的值会增加首次语义分析的耗时，编辑器自身的单请求超时仍然生效。模拟服务不响应的用例会等待约 15 秒。

每个用例都有独立的工作区、HOME 和缓存目录。运行时带 `-q`，不读取用户配置。测试为编辑器创建独立进程组，给每次回放设置时限，失败时清理遗留子进程，最后移除临时文件。任何断言失败或异常都会返回非零退出码。

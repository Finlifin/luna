# snapshot_test

用 `Snapshot<>.compare(expected, actual)` 或 `Snapshot<>.from_file(path, actual)` 比较 UTF-8 文本。默认逐字节比较，并保留最后一个换行符。显式传入 `Rules.new(.newlines = true, .trim_trailing = true, .path_separators = true)` 可将 CRLF 和 CR 统一为 LF、清除行尾空格和制表符、将反斜杠改为正斜杠。三个选项彼此独立，比较前会对两侧做相同处理。

`matches_snapshot()` 判断是否匹配。`edit_count()`、`edit(index)` 返回 diff_kit.EditOp 的行级操作，行号从零开始。行内容相同而行尾 LF 不同时仍计为替换。`unified(.context = 3usize)` 生成可由 diff_kit.apply_patch 作用于规范化 expected() 的统一补丁。每侧默认限制 4096 行，可通过 max_lines 调整。

`Fixtures<>.load(directory)` 加载目录顶层匹配 .snap 后缀的普通文件，按 UTF-8 文件名字节排序。suffix 和 max_files 可设，默认最多 1024 个文件。`compare(name, actual)` 按文件名比较，`changes(other.ref)` 列出删除、增加和变化的文件下标。快照和夹具仅读取磁盘，不改写预期文件。目录遍历依赖 std.fs 的平台支持。

从仓库根目录运行 `luna test packages/snapshot_test --sysroot library`。

## 来源与致谢

- 黄金快照与目录夹具比对工作流受 Armin Ronacher 的 **`insta`**（上游协议 `Apache-2.0`）启发，本包为独立 Flurry 实现。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。

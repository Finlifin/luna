# vfs_kit

用 `Vfs<>.new()` 按路径读取磁盘文件，或用 `.backing = .memory` 禁用磁盘回退。路径按 UTF-8 原文匹配，不做规范化，拒绝空路径和内嵌 NUL。读取失败时保留 std.io.IoErr，内存中缺失或被隐藏的路径返回 VfsErr.Missing。

`set` 复制字节，`set_text` 拷贝 UTF-8 字符串。`hide` 隐藏磁盘和内存内容，`clear_overlay` 移除覆盖并恢复当前磁盘视图。覆盖操作都不改写磁盘。用 `read` 取字节副本或 `read_text` 读取并校验 UTF-8。

`path_exists(path)` 先看覆盖层，再按 backing 决定是否查询磁盘。返回 `true` 只表示找到了这个名字，读取仍可能失败。判断未落盘的目录用 `overlay_directory(path)`，它要求至少有一个可见的下级文件，按路径分量匹配。同名文件或隐藏项会阻止该名字被视为覆盖层目录。

用 `overlay_len()` 和 `overlay_path(i)` 枚举覆盖项。合并目录时按 `.present(path)` 加入或替换文件，按 `.hidden(path)` 排除磁盘文件。索引越界返回 `null`。路径借用覆盖层存储，修改覆盖层前应结束借用。枚举不会访问磁盘。

`snapshot(paths)` 按路径首次出现次序逐个读取并去重。失败时释放构造中的快照，成功后快照独立持有路径和内容。读取不同磁盘文件之间不提供系统级原子性。Snapshot.text 直接借用快照中的 UTF-8 文本，Snapshot.read 返回字节副本。路径查找为线性扫描，适用于有限的构建输入集合。

从仓库根目录运行 `luna test packages/vfs_kit --sysroot library`。

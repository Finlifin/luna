# rope

用 `Rope<>.from_str(text)` 构建 AVL 树，每片最多 1024 字节并对齐 UTF-8 边界。分支记录两棵子树的字节数和标量数。`byte_to_char`、`char_to_byte` 接受末尾位置，对越界和拆开的 UTF-8 标量返回 null。

`insert`、`delete`、`replace` 和 `slice` 使用半开字节区间，`replace_chars` 使用半开 Unicode 标量区间。增量编辑沿搜索路径拆分、拼接并旋转，仅复制新插入的文本。更新失败时回滚节点和片段，原内容保持不变。

`to_string` 和 `slice` 返回拥有型字符串。历史节点与文本在池中保留至 `compact()` 或对象析构，长期编辑时可定期压实。常规方法支持自定义分配器。

从仓库根目录运行 `luna test packages/rope --sysroot library`。

## 来源与致谢

- 持久化绳索文本结构基于 **Hans-J. Boehm, Russ Atkinson & Michael Plass**（*Ropes: an Alternative to Strings*, SPE 1995）与 **Georgy Adelson-Velsky & Evgenii Landis**（AVL 平衡树，1962）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。

换行符 LF 也是 AVL 节点的聚合数据。`line_start` 和 `line_at` 在树上定位后只扫描一个叶片，行号从零开始，末尾 LF 后有空行。非 UTF-8 边界返回 null。`checkpoint` 和 `restore` 在常数时间保存或恢复根，快照只能用于同一对象的同一存储池。`compact` 成功后会使旧快照失效。

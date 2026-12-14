# pretty_print

在一个 `Docs<>.new()` 中用 `text`、`concat`、`join(separator, items)` 组合文档，节点持有文本并共享子树。`Doc` 只在所属文档池内有效。`render(doc, width)` 返回拥有型字符串，拒绝未知编号和溢出的缩进。构建与渲染都支持自定义 allocator。

`group(body)` 试排整个组和当前行后缀，宽度按 unicode_kit 的标量列数计算。组内 `line()` 平铺为空格，`soft_line()` 平铺为空串，组外均换行。`hard_line()` 和文本中的 LF 总是换行。`nest(step, body)` 相对增加缩进，`align(body)` 将缩进对齐到当前列。单个不可分割的文本可能超过目标行宽。渲染用显式栈，避免深树占用调用栈。

`sexpr(items)` 以括号包裹参数，折行后各项对齐。用 `quoted(value)` 转义字符串中的双引号、反斜杠、制表符和换行符。

从仓库根目录运行 `luna test packages/pretty_print --sysroot library`。

## 来源与致谢

- 分组宽度感知排版算法基于 **Philip Wadler**（*A Prettier Printer*, 1998）与 **Christian Lindig**（*Strictly Pretty*, 2000）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。

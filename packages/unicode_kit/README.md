# unicode_kit

用 `Unicode {}` 实现 `unicode_protocol.UnicodeProperties<.unicode_16_0>`，可查通用类别、东亚宽度、组合类和 XID 标识符属性。`classify(ch)` 直接返回 `GeneralCategory`。XID_Start 严格排除下划线，调用方可按词法规则另行接纳。

`normalize(text, .nfc)`、`.nfd`、`.nfkc`、`.nfkd` 依次处理递归分解、稳定排序和可选重组。Hangul 使用算法映射，其他字符使用静态 UCD 表。`Normalization<.nfkc> {}` 等实现 `Normalizer`。quick_check 执行精确比较，normalize_into 先构造临时字符串再写 ByteWriter。任意长组合序列使用线性辅助空间，逆序标记的排序最坏为平方时间。需控制分配时使用带 allocator 的 normalize 或 try_normalize。

`scalar_width` 复用 `source_map` 的 unicode-width 0.1.14 数据（Unicode 15.1，许可见 ../source_map/LICENSE-width）。`display_width` 逐标量累加，控制字符占一列，不处理制表位、换行或 emoji 字素簇。

属性与规范化表使用 Unicode 16.0.0，许可见 LICENSE-UNICODE。以附带该版本 unicodedata 的 CPython 运行 `python3 -B packages/unicode_kit/generate.py`，再执行 `luna fmt packages/unicode_kit` 可以重新生成。运行库无需 Python。

从仓库根目录运行 `luna test packages/unicode_kit --sysroot library`。

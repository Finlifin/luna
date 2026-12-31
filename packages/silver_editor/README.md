# silver_editor

UTF-8 文档模型。Editor.new(text) 使用持久化 AVL Rope。行号、选区的字节位置从零开始，范围左闭右开，显示列按制表位和 Unicode 宽度计算。line 只提取所需行。navigate 保留上下移动的目标列，常用组合符、区域旗帜、Emoji 修饰符和 ZWJ 序列按一组移动，识别 CRLF。暂未实现完整 UAX 29 或双向视觉导航。

insert 替换当前选区。replace_ranges 对原文中按升序排列、互不重叠的选区执行一次批量替换。undo、redo 通过根切换恢复内容和选区，mark_saved 设置保存点。旧根保留到 compact 或对象销毁，compact 会清空撤销和重做历史。find_next 是带重叠区的分块精确搜索。Ctrl 键绑定和 GPU 输出由宿主处理。

运行 `luna test packages/silver_editor --sysroot library`。

分支历史由应用保存 `Editor.checkpoint()` 返回的轻量 `Revision`。调用 `checkout(revision)` 可恢复相应的文本根、选区和修订号，并清空当前线性 undo/redo 栈。保存点和新修订号的分配不受影响。其他文档或 `compact()` 之前的检查点会返回 false，当前状态不变。

word_left 和 word_right 按标识符、标点和空白移动，erase 支持 .word = true。
whole_lines 排除选区末端刚好到达的下一行。edit_lines 提供缩进、反缩进、切换 Flurry
行注释、复制和删除整行，每次只进入一次撤销历史。新增换行采用初始文档的首个换行格式。

Editor.from_string 接管已有 String。byte_at 直接读取指定位置的原始字节。slice(start, end) 只复制所需的 UTF-8 片段，越界、逆序或截断字符时返回 null。两者都保留当前选区。

viewport 返回包含指定列范围的字形簇对齐片段，start 是文档绝对字节位置，column 是行内显示列。默认保留 4096 字节以内的完整行。终端横向滚动时可传入 .bounded = true，将整行阈值降至 256 字节。hit(line, usize.MAX) 直接定位行尾，跳过 CRLF。

显示列索引只缓存最近访问的一条长行。按需分块扫描，在字形簇边界建立间隔约 128 字节的索引，行长超过 64 KiB 时新索引的间隔改为约 512 字节。编辑、撤销和重做保留改动点之前的有效前缀。跳到长行末尾需要扫描尚未索引的部分，跨块的超长字形簇会扩大临时读取范围。按词移动仍会提取整行。

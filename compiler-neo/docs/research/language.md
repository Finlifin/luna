# 从语言契约到编译器操作

依据 [语法](../../../docs/grammar/index.md)、[编译专题](../../../docs/compilation/) 与
[标准协议](../../../library/builtin/protocols/)。下表列出设计选择及必须验证的反例。

|操作|表示与边界|关键检查|
|---|---|---|
|读输入|VFS 快照拥有数据，SourceSpan 以 quote 绑定 map 和 file。Slice、str 显式标注来源，改写时用 CowStr|重载产生新文件身份，旧 span 仍解释旧字节。拒绝跨表投影|
|建树|按单元使用 std.mem.ArenaAllocator，短期有界缓冲用 FixedBufferAllocator。容器用默认 A、quote .allocator、DecideAllocErr 和 deliver_alloc|默认句柄 OOM 中止，自定义路径返回 AllocErr，失败时回滚已插入索引。释放 arena 前先析构拥有型资源|
|热数据|newtype 区分索引域，OptionCase 利用不可构造位型。packed.bit 放标志，packed.byte 放无对齐线格式，用 'bitvec 切片|测 ?Id 大小及最大合法值，拒绝溢出和取非对齐字段地址|
|扫描|discrete_tag pattern enum 描述字节区间，分组 enum 表达载荷。pure comptime fn 生成表，Simd 仅加速连续段|标量与向量对齐比较尾部、注释优先级、空白敏感运算符和 UTF-8 边界|
|访问池|VariantPatternView、StructPatternView、ListPatternView 隐藏 SoA 索引。只为稳定观察提供 Stable 协议|回滚后不得重用旧观察。指针视图实现 AsCell，拥有者暴露 spec fn buffer 和 outcomes|
|解约束|direct_passing 装只读目标，inline effect 流式遍历，阻塞才 catch k 并由 TypedContinuation 在 BoundedStackPool 内受控恢复|测重复唤醒、预算耗尽、候选撤销、清理次数。Linear 票据须明确消费，Drop 守卫负责普通资源|
|特化与冻结|Foo<T> 保留 NF 头，Calc(T) 归约。comptime self 值引用。协议按 phase 选取，直接调用的双阶段方法分 trait|比较同体异头、相同 core 不同 substitution、局部 impl 可见性。PTC 只管类型命题|
|增量与输出|meta.reflection + inline for 派生头部和正文两个哈希、Display 与序列化，未知属性键或类型编译期拒绝|确定性顺序和转义，禁止哈希地址。仅改正文时保留独立的头查询|
|模块和错误|按职责拆 impl:name 与 impl use。IO 和解码错误组成开放行，在驱动用 HandleError 与 .use(adaptor)! 转换|保留原始定位和错误域，恢复诊断走 effect，错误返回走错误 ABI|

先核对 ecosystem 的 cli、collections_ext、numerics 等协议，再由 packages 提供实现。
编译器自己的节点语义留在前端。comptime 生成的 CMTT 代码仍须在插入点检查阶段、作用域及资源。

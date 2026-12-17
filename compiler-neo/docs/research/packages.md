# 基础包复用决策

核对 [包目录](../../../packages/README.md) 和各包 src/lib.fl 及实现。
A 表示源码存在 quote allocator 路径，未保证每个方法都消去默认 AllocErr。
B 表示借用、调用者提供缓冲或外部资源，无统一 quote allocator 入口。
以下按接口评估，未对所有包重新测吞吐或运行原生测试。

|包|分配|可直接使用的接口与成本边界|
|---|---|---|
|index_vec|A|Idx / IndexVec 密集随机访问，稀疏域避免按最大 ID 扩容|
|arena_kit|A|TypedArena 分块追加，StringArena 冻结文本，另用 quote 约束实例归属|
|intern_kit|A|HashCons 去重 DAG，ConcurrentInterner 用于共享项，局部项避免竞争|
|source_map|A|SourceMap.add 与 slice_bytes 复用快照，SourceSpan 压缩偏移，检查可表示范围|
|diagnostic|A|Report、Label 延迟到渲染才查行列，试探期隔离报告|
|vfs_kit|A|Vfs / Snapshot 共享只读输入，overlay 需独立内容身份|
|mmap_kit|B|Mapping / ReadView 零拷贝，映射生命周期覆盖所有借用|
|rope|A|Rope 局部编辑，按版本生成扫描快照，避免每次查询展平|
|unicode_kit|A|classify / display_width 计算显示宽，LSP 另计 UTF-16|
|automata|A|Dfa / CharSet 表驱动转换，限制状态规模|
|regex_engine|A|RegexMatcher 与 regex_uses_tdfa 检查静态模式，嵌套注释需计深度|
|pretty_print|A|Docs / Doc 先构造布局再按宽度渲染，限制深度|
|num_big|A|BigInt / BigRational 精确字面量，限制位数|
|apint|A|APInt 有限位宽运算，显式选溢出语义|
|apfloat|A|Format / Operation 指定目标格式与舍入，避免宿主浮点二次舍入|
|ordered_map|A|OrderedMap 保持迭代顺序，跨线程合并先排序|
|persistent_collections|A|PersistentVector / PersistentMap 共享快照，控制历史保留|
|rollback_kit|A|UndoLog / RollbackMap 只撤销变动，外层用 Linear 约束 checkpoint|
|union_find|A|RollbackUnionFind 合并等价类，结构匹配另做 occurs check|
|incremental|A|Database.request / finish / cancel / invalidate 记录依赖，单飞调度另管|
|small_vec|A|SmallVec 内联短列表，测溢出到堆的阈值|
|thin_vec|A|ThinVec 缩小节点中的描述符，访问增加间接层|
|slot_map|A|SlotKey 代际检查可删除任务，跨会话不持久化|
|soa_kit|A|SoaRecord 分列访问，冷载荷分离|
|dataflow|A|Worklist / Solution 仅重算变化边，限制不动点步数|
|graph_kit|A|DirectedGraphView 复用 CFG，避免复制邻接表|
|parallel_kit|A|ThreadPool / TaskGroup 批处理单元，活动 continuation 不迁移|
|llvm_kit|B|Llvm / Builder 动态绑定，句柄限于单次后端会话|
|target_kit|B|Architecture / DataLayout 解析目标布局，缓存目标上下文|
|object_kit|B|ObjectFile.parse 借用对象字节，按需查节和符号|
|dwarf_kit|B|DebugUnit.write_lines 写既有 Slice，检查容量|
|regalloc|A|Intervals / Allocation 留给原生后端，LLVM 路径跳过|
|machine_code|B|Assembler / Fixup 限定指令集，暂缓接入|
|cli_kit|A|CommandNode / parse_argv 用于多级选项，ArgvList.push 显式处理 AllocErr|
|snapshot_test|A|Fixtures / Rules 做稳定快照，差异计算留在测试|
|property_test|A|Seeded / check 固定种子重放，约束输入规模|

接线前先验证 SourceSpan 对自定义 SourceMap 实例的类型兼容性。
llvm_kit 已绑定 Add/Sub/Mul、Call2、Phi、Load2、Store、StructGEP2。
按 IIR 首次需要在该包补通用 LLVMBuildGEP2、LLVMBuildSwitch、
LLVMBuildFAdd 和有符号/无符号除法及其包装，连同模块验证和对象执行测试一起交付。

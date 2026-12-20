# 后端前沿论文机制档案（二）：mold 并行链接、Wild 增量热补丁、Propeller/Ext-TSP 布局、有界内存流式水合与 ELF64 Linux x86-64 ABI

> **文档定位**：面向 [Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md) §八的实施级技术机理档案，服务 `luna_hydrate`（并行 · 增量 · 有界内存流式三路径水合链接器）、`CguProduct` 二进制协议与 `flurry_rt` 零 `crt` 原生运行时的实现与评审。
> **核心目标**：精确固化 `mold`（ASPLOS '27）、`Wild` 增量热补丁、`Propeller`（ASPLOS '23）+ `Ext-TSP`（IEEE TC '20）、**三阶段有界内存流式 ELF 链接器（`--hydrate-mem-budget`）与比特确定性证明**，以及完整 Linux x86-64 ELF64 ABI / TLS / `.eh_frame` / `_start` / C FFI 导入规则，并给出完整 **Flurry DOD 映射**。
> **权威语义边界**：严格遵守 [`AGENTS.md`](../../../AGENTS.md) §5（无 `Option`/`Result`、点分隔路径、`PascalCaseErr` 错误枚举、运行时依赖 allocator 与 `DecideAllocErr`/`deliver_alloc`、`CertifiedBound` 单调帧上界、零 `crt*.o`/零 `cc`/`ld` 纯 Flurry 交付）及 `flurry-dod-programming` 规范。

---

## 目录

1. [`mold`（ASPLOS '27）：全管线无锁数据并行 ELF64 链接架构](#1-moldasplos-27全管线无锁数据并行-elf64-链接架构)
2. [`Wild`：Dev 模式毫秒级增量热补丁链接架构](#2-wilddev-模式毫秒级增量热补丁链接架构)
3. [`Propeller`（ASPLOS '23）与 `Ext-TSP`：零反汇编热冷代码与大页布局](#3-propellerasplos-23与-ext-tsp零反汇编热冷代码与大页布局)
4. [有界内存三阶段流式 ELF 链接器（`--hydrate-mem-budget`）与比特确定性证明](#4-有界内存三阶段流式-elf-链接器--hydrate-mem-budget与比特确定性证明)
5. [ELF64 Linux x86-64 ABI、TLS 松弛、`.eh_frame`、极简 `_start` 与 C FFI 导入器](#5-elf64-linux-x86-64-abitls-松弛eh_frame极简-_start-与-c-ffi-导入器)
6. [Flurry DOD 映射：`CguProduct`、`SymbolTable` 与流式分窗分配器](#6-flurry-dod-映射cguproductsymboltable-与流式分窗分配器)
7. [经核实核心参考文献](#7-经核实核心参考文献)

---

## 1. `mold`（ASPLOS '27）：全管线无锁数据并行 ELF64 链接架构

- **核心文献**：Rui Ueyama. *mold: A Massively Parallel Linker*. Accepted to ASPLOS 2027 (`arXiv:2608.23228`) 及 `mold` 架构设计文档（`docs/design.md`）。
- **性能基线**：通过把传统链接器（GNU `ld` / LLVM `lld`）的串行耦合循环彻底拆解为全核无锁数据并行阶段，`mold` 实测比 `lld` 快 **2.4–16.1×**、比 GNU `ld` 快最高 **112×**。

### 1.1 打破串行死结：解耦解析与符号消解

传统链接器之所以难以扩展至多核，根源在于把「输入对象解析 + `.a` 静态库按命令行顺序提取成员 + 符号表写入」耦合在同一个串行循环里（是否提取某个 `.a` 成员取决于当前时刻未定义符号集合）。`mold` 的第一条架构原则是**彻底解耦阶段边界**：

1. **全并行输入解析**：所有输入目标（在 Flurry 中为原子 `CguProduct`；C FFI 场景包含 `.o`/`.a`/`.so`）预先分配确定性全局优先序 `file_priority: u32`，全核并发映射/解析各自的节区头、符号表与重定位表；
2. **全核无锁符号表归并**：按阶段栅栏（Barrier）推进，每个阶段内全是尴尬并行（embarrassingly parallel）或基于原子 CAS 的无锁操作，绝不使用粗粒度全局互斥锁。

### 1.2 无锁 CAS 符号消解与确定性优先级全序

为保证并行执行与单线程执行产出 **100% 比特一致**的获胜定义（Winner），每个全局符号槽位存储一个可原子 CAS 更新的紧凑胜者描述符 `(rank, file_priority, sym_idx)`，按严格全序比较：

$$\text{Priority}(\text{sym}) = \big(\text{BindRank},\; -\text{file\_priority}\big)$$

| `BindRank`（数值越大优先级越高） | 符号类别 | 冲突与合并语义（ELF64 / Flurry 边界） |
|---:|---|---|
| **5** | Strong Defined（`STB_GLOBAL`, `shndx != SHN_UNDEF/COMMON`） | 两个 Strong Defined 碰撞（纯 Flurry 同 `CguAtomKey` 在进入前已去重；外部 C `.o` 冲突则记入无锁重复定义诊断队列，除非 `SHT_GROUP` COMDAT 已先完成组胜者筛选） |
| **4** | Weak Defined（`STB_WEAK`, 已定义） | 任意 Strong 覆写 Weak；两个 Weak 取 `file_priority` 最小者胜出 |
| **3** | Tentative / Common（`SHN_COMMON`） | 任意已定义覆写 Common；多 Common 保留最大 `st_size` 与最大对齐 `st_value` |
| **2** | Shared Library Defined（`.so` DSO 导出） | 任意静态对象定义覆写 `.so`；多个 `.so` 取 `file_priority` 最小者 |
| **1** | Undefined Reference（`SHN_UNDEF`） | 仅登记引用关系；若终态仍为 1 且非弱引用（`STB_WEAK` 未定义解析为 0），水合门禁报错 |

**无锁 CAS 插入循环（纯 Flurry 无弱符号包袱）**：
- 在分片并发哈希表（Concurrent Sharded Swiss/Open-Address Table）中定位符号名对应的 `SymbolEntry`；
- 线程打包候选 64-bit 字 `cand = (rank << 60) | ((MAX_FILE - file_priority) << 32) | sym_slot`；
- 执行无锁循环：读取 `cur = entry.winner.load(.acquire)`；若 `cand <= cur` 立即返回（无需写总线，避免缓存行乒乓！）；否则尝试 `compare_exchange_weak(cur, cand, .acq_rel, .acquire)` 直到成功或被更高优先级胜出者超越。
- **Flurry 零包袱红利**：纯 Flurry 原子 CGU 以确定性 `CguAtomKey` 命名且**无弱符号顺序覆盖、无 `.a` 静态库扫描顺序依赖**——所有纯 Flurry 导出均天然唯一，上述完整优先全序仅在挂载外部 C FFI（`.o`/`.a`/`.so`）时发挥仲裁作用！

### 1.3 并行标记-清扫死节区裁剪（Parallel Mark-Sweep `--gc-sections`）

1. **根集（GC Roots）标记**：
   - 程序入口 `_start`、动态导出符号（`--export-dynamic` / `^wasm.export` / `^attrs.ffi.export`）、`.init_array`/`.fini_array`/`.preinit_array`、`SHF_GNU_RETAIN` 及 Flurry `HydrationManifest` 声明的保留原子，并行置位 `is_alive.store(true, .relaxed)` 并推入各线程本地双端队列。
2. **并行工作窃取遍历（Work-Stealing BFS/DFS）**：
   - 工作线程弹出存活节区 `sec`，扫描其全部重定位目标符号 `sym` → 找到其所属定义节区 `target_sec`；
   - 通过 `target_sec.is_alive.swap(true, .relaxed) == false` 做**无锁单次入队保证**（每个节区在整个 GC 过程中至多被压栈 1 次！），空闲线程从其他线程队列尾端窃取任务，直至全局收敛。
3. **关键边角规则——`.eh_frame` FDE 反向存活不变量**：
   - `.eh_frame` 中的 FDE（Frame Description Entry）引用其对应函数 `.text` 节区，但**FDE 绝不能作为 GC 根保活死函数**！相反，是存活函数反向保活它的 FDE（若函数死去，其 FDE 连同仅由该 FDE 引用的 LSDA 节区一并裁剪）。

### 1.4 并行内容哈希安全相同代码折叠（Parallel Content-Hash Safe ICF）

`mold`（`arXiv:2608.23228`）将 ICF 严格形式化为有向图上的 **互模拟等价（Bisimulation Equivalence）** 问题：每个只读可执行/只读数据节区是图顶点，其重定位列表是带标签 `(offset, reloc_type, addend)` 的有向出边。两个节区等价当且仅当：① 原始字节流与节区标志相同；② 重定位数量、位置、类型与加数完全相同；③ 对应重定位指向的目标节区也互模拟等价（支持自递归与互递归函数折叠！）。

#### 1-维 Weisfeiler-Leman（1-WL）并行哈希细化算法

为避免 Hopcroft 经典分区细化的串行锁竞争，`mold` 采用改编自 Schätzle 等人（MapReduce 互模拟归约）的 **1-WL 迭代密码学哈希细化**：

```text
parallel_safe_icf(eligible_sections):
  -- Round 0（内容初哈希，全核尴尬并行）:
  for s in eligible_sections (parallel):
    -- 若 s 的地址可观察（Safe ICF 标记 addr_taken == true），赋予唯一不可折叠盐值 (UNIQUE_SALT, s.id)
    if s.is_addr_taken:
      H[0][s] = blake3("UNIQUE", s.global_id)
    else:
      -- 对清空重定位洞后的字节流 + 节区对齐/标志 + 重定位(off, type, addend) 列表求 128/256-bit 哈希
      H[0][s] = blake3(s.canonical_bytes, s.flags, s.reloc_shape)

  -- Round k = 1, 2, ...（迭代传播邻域哈希，每轮全核无锁并行）:
  prev_unique_classes = count_distinct(H[0])
  loop k = 1..MAX_ROUNDS:
    for s in eligible_sections (parallel):
      if s.is_addr_taken:
        H[k][s] = H[k-1][s]
      else:
        -- 按重定位偏移确定性排序，拼接所有重定位目标在第 k-1 轮的哈希
        H[k][s] = blake3(H[k-1][s], [ H[k-1][target(r)] for r in s.relocs ])
    cur_unique_classes = count_distinct(H[k])
    if cur_unique_classes == prev_unique_classes:
      break   -- 分区单调细化，等价类数量不再增加即达到精确互模拟不动点！
    prev_unique_classes = cur_unique_classes

  -- 确定性代表元选取：每个等价类中取 global_id 最小者为 Leader，其余重定向至 Leader 并标记 discarded
```

- **Safe ICF 地址唯一性保障**：C/C++ 及 Flurry 函数指针比较要求对取过地址的函数保持 `&f != &g`。编译器在 `CguProduct` 导出表中设置 1-bit `addr_taken`（对接 LLVM/Clang 的 `.llvm_addrsig` 节区），上述算法在 Round 0 直接为 `addr_taken` 节区注入唯一盐值，确保绝不误折叠可观测地址函数；无地址逃逸的泛型单态化函数（如 `Vec<u32>.push` 与 `Vec<i32>.push` 或 `BitVec` 相同实例化）则被安全折叠！
- **复杂度**：典型程序仅需 **3–6 轮**即收敛（直径极小），每轮严格 $O((|V| + |E_{\text{reloc}}|) / P)$ 并行线性时间。

### 1.5 并行字符串合并、零拷贝输出与合成节区

1. **并行 `SHF_MERGE | SHF_STRINGS` 合并**：
   - 将所有可合并只读字符串/定长常量按哈希高 $B$ 位（如 $2^8 = 256$ 个分片）路由至对应无锁并发分片表，并行插入去重；最后对 256 个分片的大小做一次前缀和即可确定每个唯一字符串的最终偏移，全过程无全局锁。
2. **零拷贝并行重定位与输出缓冲**：
   - 计算完全部节区布局与精确 `(vaddr, file_off)` 后，主线程预分配目标文件（`ftruncate` + `mmap(MAP_SHARED)` 或流式 `pwrite`）；
   - 所有存活输入节区占据输出文件中**两两不相交的字节区间**，全核线程无锁并发拷贝字节流并原地应用全部重定位（`apply_reloc`）。
3. **关键合成节区（Synthetic Sections）**：
   - **`.plt` / `.got` / `.got.plt`**：对外部动态符号分配 8B GOT 槽与 16B PLT 桩（优先 Full RELRO + `DF_BIND_NOW`，零延迟解析安全漏洞，可简化为单条 8B `jmp *sym@GOTPCREL(%rip)` 的 `.plt.got`！）；
   - **`.relr.dyn`（`DT_RELR` / `SHT_RELR` 压缩相对重定位）**：用于 PIE / `.so` 替代动辄数十 MB 的 24B/条 `R_X86_64_RELATIVE` 表，采用 **奇偶位图编码（Odd/Even Bitmap）** 将每条相对重定位从 24 字节压缩至平均 **$\approx 1$ 比特**：
     ```text
     encode_relr(sorted_relative_addrs: Slice<u64>) -> Vec<u64>:
       -- 所有需相对重定位的地址必须按 8 字节对齐（LSB == 0）且严格升序
       i = 0
       while i < len:
         base = addrs[i]
         emit(base)                    -- 偶数条目 (bit 0 == 0)：重定位 *base += load_bias，设游标 where = base + 8
         where = base + 8; i += 1
         loop:
           bitmap: u64 = 0
           while i < len and addrs[i] >= where and addrs[i] < where + 63 * 8:
             delta = addrs[i] - where
             if (delta % 8) != 0: break  -- 非 8B 对齐无法并入位图，留待下一偶数基准
             bit_idx = delta / 8         -- 0..62
             bitmap |= (1 << (bit_idx + 1))
             i += 1
           if bitmap == 0: break
           emit(bitmap | 1)            -- 奇数条目 (bit 0 == 1)：bit 1..63 覆盖 [where, where + 63*8)，游标推进 504B
           where += 63 * 8
     ```
   - **`.eh_frame` & `.eh_frame_hdr`**：并行按内容哈希去重 CIE（Common Information Entry），过滤仅保留存活函数的 FDE，修正 FDE 的 `cie_pointer` 与 `pc_begin` 相对偏移；最后按 `pc_begin` 并行排序生成 `.eh_frame_hdr` 的 `(initial_loc: i32, fde_ptr: i32)` 二分查找表（运行时展开查询 $O(\log N)$）；
   - **`.note.gnu.build-id`（并行分块 Build-ID）**：输出文件写入完成后，将文件切分为固定 **1 MiB 块**，全核并行计算每块的 SHA-256 / BLAKE3 摘要，再对摘要数组做一次根节点哈希写入 `.note.gnu.build-id` 预留槽——时间复杂度 $O(\text{FileSize} / P)$ 且完全与线程数无关（100% 比特确定）！

---

## 2. `Wild`：Dev 模式毫秒级增量热补丁链接架构

- **核心工程来源**：David Lattimore, *Designing Wild's Incremental Linking*（`davidlattimore/wild` 设计文档与 `linker-diff` 验证体系）。
- **在 Flurry 中的定位**：与 TPDE 极速单遍编译组成 **`debug` 模式热增量黄金闭环**——编辑单个 Flurry 函数后，仅用 TPDE 重编 **1 个原子 CGU**，再由 `luna_hydrate` 的增量路径在毫秒级完成原地热补丁落盘，彻底免除整包重链接与系统 `ld` 启动。

### 2.1 三种运行模式与增量状态索引

1. **Non-Incremental（普通全量）**：标准零松弛紧凑输出（用于 Release / CI）。
2. **Initial-Incremental（首次增量构建）**：执行全量链接的同时，在关键节区与合成表预留可控比例的 **松弛空间（Slack Space）**，并同步写出紧凑的伴随状态索引文件（`*.hydrate-state`，记录每个 `CguAtomKey` 的摘要、已分配虚拟地址、槽位容量、导出/导入与反向重定位索引）。
3. **Incremental-Update（增量热补丁更新）**：对比新旧 `CguAtomKey -> Digest256` 映射，仅针对脏集合 $\Delta$（修改/新增/删除的原子 CGU）执行局部修补。

### 2.2 预分配节区松弛空间与稳定间接跳转槽

增量链接的核心难题是**地址雪崩（Layout Shift）**：一旦一个被修改的函数体积增长了 16 字节，如果直接把后续所有函数往后挤，就会导致成千上万条跨函数 `call rel32` 与数据引用全部失效，退化为全量重链接。`Wild` 式架构通过两层缓冲彻底阻断地址雪崩：

1. **分级松弛空间与空闲块管理（Section Slack & Free-List）**：
   - **局部尾随松弛（Local Per-CGU Slack）**：在首次增量布局时，为每个函数 CGU 尾部预留可配置松弛（例如 `max(32B, align_up(size * 0.25, 16))`），填充 `0xCC`（`INT3` 陷阱字节，防止越界误执行滑行）；
   - **节区级全局松弛池（Global Section Slack Pool）**：在 `.text`、`.rodata`、`.data`、`.got`、`.plt` 末尾额外预留大块松弛区（如原体积的 +50%，并配合空闲区间按尺寸分桶的 Free-List），专供新增 CGU 或超出局部松弛的膨胀 CGU 搬迁使用。
2. **稳定间接层（GOT / 5-Byte Trampoline Jump Slots）**：
   - 在 Dev 增量模式下，跨 CGU 调用与地址逃逸函数可选择通过固定位置的 **5 字节 `jmp rel32` 跳板槽（Jump Slot）** 或 GOT 槽路由（仅对热变更层启用，Release 路径零开销）；
   - 当某函数体膨胀超过其局部松弛而被搬迁至全局松弛池新地址 `new_addr` 时，**所有外部调用方与函数指针完全不需要修改**——链接器仅需原地改写该 CGU 唯一的 5 字节跳板 `E9 <new_addr - (slot + 5)>`（或 8 字节 GOT 项）！

### 2.3 脏 CGU 重定位差分（Dirty-CGU Relocation Diffing）与退化条件

```text
incremental_patch(state, dirty_cgus):
  for cgu in dirty_cgus:
    1. 检查结构/ABI 退化门禁（见下表）；若触发任意门禁 -> 立即 abort 增量，切换全量并行/流式重链！
    2. 符号导出/导入差分：
       - 若 cgu 新增外部导入，从全局松弛 GOT/PLT 池分配槽位；
       - 若 cgu 删除导出符号且仍被其他未变更 CGU 的反向索引引用 -> 报未定义符号错误。
    3. 放置决策：
       - Case A (new_size <= old_slot.capacity):  -- 命中率 > 90%（日常函数体微调）
           原地覆写 [old_slot.file_off .. +new_size]，尾部补 0xCC；
           仅重新应用 cgu 自身的出边重定位！零调用方触碰！
       - Case B (new_size > old_slot.capacity 且全局松弛池可分配):
           归还 old_slot 至 Free-List（原地址若被外部直接引用且无跳板，则先查反向引用表 patch 调用方；
           若启用跳板，仅原地改写 5B jmp rel32 跳板！）；
           写入 new_slot 并应用 cgu 出边重定位。
    4. 更新 state 索引与增量调试行号片段；安全发布可执行文件。
```

- **必须退化为全量重链接（Fallback to Full Relink）的精确边界**：
  1. 任意节区（`.text`/`.rodata`/`.data`/`.got`/`.plt`/`.rela.dyn`）的全局松弛池耗尽；
  2. 涉及静态 TLS（`.tdata`/`.tbss`）尺寸变化（会影响 `%fs:0` 负偏移基址，导致所有 `R_X86_64_TPOFF32` 失效）；
  3. 外部 `.so` 动态依赖清单（`DT_NEEDED`）增减或 ELF `PT_LOAD` 段数量/权限变更；
  4. 脏 CGU 数量超过阈值（如 $|\Delta| > 15\%$ 总 CGU 数，全量并行链接反而更快）；
  5. 任何 `HydrationContract.certified_max_frame` 契约校验失败。
- **Linux `ETXTBSY` 安全发布与 `linker-diff` 验证**：
  - Linux 禁止直接对正在运行的二进制 `open(O_WRONLY)` 覆写（返回 `ETXTBSY`）；若目标文件当前处于执行占用或需要事务原子性，采用支持 CoW 的 `FICLONE`（Btrfs/XFS）克隆后原地 `pwrite` + 原子 `rename`（不支持 CoW 时退化为先 `unlink` 再创建或全量写入临时文件后 `rename`）；
  - 借鉴 `Wild` 的 **`linker-diff`** 校验方法：在 CI 回归中对同一修改序列对比「增量热补丁输出」与「从零全量链接输出」的语义、符号绑定与行为等价性，杜绝增量状态漂移。

---

## 3. `Propeller`（ASPLOS '23）与 `Ext-TSP`：零反汇编热冷代码与大页布局

- **核心文献**：
  - Han Shen, Krzysztof Pszeniczny, Rahman Lavaee, Snehasish Kumar, Sriraman Tallam, Xinliang David Li. *Propeller: A Profile Guided, Relinking Optimizer for Warehouse-Scale Applications*. ASPLOS 2023, DOI: `10.1145/3575693.3575727`.
  - Andy Newell, Sergey Pupyrev. *Improved Basic Block Reordering* (`Ext-TSP`). IEEE Transactions on Computers (TC) 2020, 69(12):1784–1794, DOI: `10.1109/TC.2020.2982888`.

### 3.1 精确 `Ext-TSP` 目标函数

传统基本块布局（Pettis-Hansen）只最大化相邻 fall-through 边权重，忽略了“虽然不是紧邻 fall-through，但把高频跳转目标放在附近（同缓存行/同 1 KiB 局部窗口内）”对现代 CPU I-Cache 与 BTB（Branch Target Buffer）预取的巨大收益。`Ext-TSP`（Extended Traveling Salesperson Problem）引入**距离衰减评分模型**。

给定某函数的基本块有向加权图 $G = (V, E, w, \text{size})$ 与一个线性字节布局 $\pi$（将每个基本块 $u \in V$ 映射到起始字节地址 $\text{addr}_\pi(u)$）。对每条控制流边 $e = (u, v) \in E$（执行权重 $w(e)$），定义从源块末尾到目标块起点的有向字节跳距：
$$d_\pi(u, v) = \text{addr}_\pi(v) - \big(\text{addr}_\pi(u) + \text{size}(u)\big)$$

边 $e = (u, v)$ 在布局 $\pi$ 下的得分 $\text{Score}_\pi(u, v)$ 为（LLVM / Propeller 实测标定的标准默认参数）：

$$\text{Score}_\pi(u, v) = \begin{cases} w(u, v) \cdot W_{\text{ft}} & \text{if } d_\pi(u, v) = 0 \quad \text{（Fall-through 直落）} \\[6pt] w(u, v) \cdot W_{\text{fwd}} \cdot \left(1 - \dfrac{d_\pi(u, v)}{D_{\text{fwd}}}\right) & \text{if } 0 < d_\pi(u, v) < D_{\text{fwd}} \quad \text{（近距离前向跳转）} \\[8pt] w(u, v) \cdot W_{\text{bwd}} \cdot \left(1 - \dfrac{|d_\pi(u, v)|}{D_{\text{bwd}}}\right) & \text{if } -D_{\text{bwd}} < d_\pi(u, v) < 0 \quad \text{（近距离后向/循环跳转）} \\[6pt] 0 & \text{otherwise} \end{cases}$$

其中标准常数（对应 LLVM/Propeller 默认阈值）：
- **$D_{\text{fwd}} = 1024$ 字节**（前向最大收益距离），**$W_{\text{fwd}} = 0.1$**；
- **$D_{\text{bwd}} = 640$ 字节**（后向最大收益距离），**$W_{\text{bwd}} = 0.1$**；
- **$W_{\text{ft}} = 1.0$**（条件分支 fall-through；无条件直落可取 $1.05$ 以优先消去多余无条件 `jmp` 指令）。

总目标为寻找布局 $\pi^*$ 最大化：
$$\text{ExtTSP}(\pi) = \sum_{(u, v) \in E} \text{Score}_\pi(u, v)$$

### 3.2 `Ext-TSP` 链合并与切分重组算法（Chain Splitting & Merging）

`Ext-TSP` 是 NP-hard 问题；Newell & Pupyrev 提出的贪心 **链切分-合并（k-Split / 3-Way Merge）** 启发式在毫秒内达到接近精确 ILP 解的 I-Cache 收益：

1. **初始化**：每个至少有一次执行计数（或静态推断热权重 $> 0$）的基本块构成一条单元素链 $C_i = [b_i]$；所有零权重冷块（含 Flurry `^cold` 错误/panic/unwind 路径）直接剥离进冷链集合，送往 `.text.cold`。
2. **迭代贪心合并（含链切分重组）**：
   - 在所有存在跨链热边的有序链对 $(C_1, C_2)$ 中，评估以下合并形态的增量得分 $\Delta \text{ExtTSP} = \text{Score}(C_{\text{merged}}) - \text{Score}(C_1) - \text{Score}(C_2)$：
     - **直接拼接（Concat）**：$C_1 \cdot C_2$；
     - **切分重组（Split-and-Merge）**：当 $|C_1| \le L_{\max}$（默认 $L_{\max} = 128$ 块）时，枚举 $C_1$ 中每个合法切分点 $k$ 将 $C_1$ 拆为前缀 $X$ 与后缀 $Y$（$C_1 = X \cdot Y$），评估 4 种重组排列：
       $$X \cdot C_2 \cdot Y, \qquad Y \cdot C_2 \cdot X, \qquad C_2 \cdot Y \cdot X, \qquad Y \cdot X \cdot C_2$$
       （若 $C_1$ 包含必须固定在函数入口的基本块 $b_{\text{entry}}$，则仅允许保持 $b_{\text{entry}}$ 位于合并链首部的排列！）；
   - 选取使 $\Delta \text{ExtTSP}$ 严格为正且最大的合并操作执行，并仅增量更新与新链相邻链对的候选增益缓存（优先队列/边增益表）；直至不再存在正增益合并。
3. **最终链排序（Execution Density Sort）**：
   - 对剩余不相连的热链按**执行密度** $\rho(C) = \frac{\sum_{b \in C} \text{exec\_count}(b)}{\sum_{b \in C} \text{size}(b)}$ 降序排列（入口链保留在最前或经热区拆分独立放置），把执行密度最高的循环内核死死挤进同一 32 KiB L1 I-Cache 窗口。

### 3.3 函数间聚类（CDSort）与 4 KiB / 2 MiB 大页热冷布局

基本块内重排完成后，水合层对全程序存活函数（及拆分出的函数热片段）执行**跨函数调用图聚类**：

1. **CDSort（Cache-Directed Sort，取代早期 HFSort）**：
   - 将调用图视为带权有向图（边权为静态/PGO 调用频度 $w(f \to g)$），每条函数链维持字节尺寸与密度；
   - 迭代合并高频调用对 $(C_f, C_g)$，评分模型显式计入 **4 KiB 页面局部性（iTLB 页内距离）** 与 **64B 缓存行跨界惩罚**，并对单条合并链施加最大页面集群上限（如 1 MiB / 2 MiB 防止冷函数稀释热页）。
2. **三段式物理布局与 2 MiB Hugepage 对齐**：
   - **`.text.hot`（2 MiB 巨页对齐）**：全部高密度热函数与热基本块链连续紧排，并在段首尾按 2 MiB 对齐，使 Linux 透明大页（THP / `MADV_HUGEPAGE`）用 **极少数（1–4 个）2 MiB iTLB 项** 覆盖整个热点工作集（消除百万行大型二进制严重的 iTLB thrashing！）；
   - **`.text`（4 KiB 对齐）**：温路径函数；
   - **`.text.cold`（独立放置于代码段末端）**：全部 `^cold` 错误处理、`!E` 异常分支、`runtime_abort`、冷 `Drop` 路径彻底放逐，永不污染 L1 I-Cache 与热 iTLB 页。

### 3.4 零反汇编红利：直接消费 `CguProduct` 基本块摘要

| 方案 | 块切分与重排载体 | 工程开销与痛点 |
|---|---|---|
| **BOLT** | 链接后整包反汇编 ELF → 重建 CFG → 重写机器码 | 单机内存爆炸、构建串行长尾、无法分布式增量 |
| **LLVM Propeller（ASPLOS '23）** | 为每个基本块生成独立 ELF Section（Basic Block Sections） | ELF 节区头与符号表暴涨（每块 64B `Shdr` + 大量跨块重定位）且需额外跳转松弛 |
| **Flurry `luna_hydrate`** | **`CguProduct` 原生内置紧凑 `BbLayoutEntry`（仅 24B/块）+ 相对偏移分支修补点** | **零反汇编、零 ELF Section 头爆炸**；直接对紧凑块摘要跑 `Ext-TSP`，仅在块序真正发生变化时才按 `BranchPatchSite` 调整末端 `jcc`/`jmp`（可反转条件码消除多余跳转并自动收缩 `rel32 -> rel8`）！ |

---

## 4. 有界内存三阶段流式 ELF 链接器（`--hydrate-mem-budget`）与比特确定性证明

### 4.1 痛点与数学解耦目标

传统链接器（`ld`/`lld` 以及全内存 `mold`）在面对千万行级工程（如 Chromium、大型自举编译器集群）时，因将所有目标文件的机器码段、重定位表和常占总体积 **80%+** 的 DWARF 调试信息全部常驻内存（或 `mmap` 产生巨量脏/活跃页），动辄耗费 **30–60 GiB RSS**，导致 8–16 GiB 内存开发机直接 OOM。

Flurry 的 **Streaming Hydration Path（`--hydrate-mem-budget=<MiB>`）** 依托 `CguProduct` **严格的三分节磁盘格式（`[Header | Payload | Debug]`）**，将链接峰值 RSS 与项目总机器码体积 $S_{\text{code}}$、总调试体积 $S_{\text{debug}}$ 彻底解耦：

$$\text{PeakRSS}_{\text{stream}} = O\!\Big(|V_{\text{sym}}| \cdot 32\text{B} + |V_{\text{sec}}| \cdot 48\text{B} + T \cdot B_{\text{chunk}}\Big)$$

即使工程包含 20 GiB 机器码与 80 GiB DWARF（合计 100 GiB 输入），在 `--hydrate-mem-budget=2048`（2 GiB 预算）下依然可在 8 GiB 机器上稳定完成全功能链接（含 GC、Safe ICF、自底向上 IPRA、`Ext-TSP` 与完整 DWARF）。

### 4.2 三阶段流式水合精确流程

```mermaid
flowchart LR
    DISK[("磁盘上的 N 个 CguProduct\n严格分节: [Header | Payload | Debug]")]
    DISK -->|"仅读紧凑 Header\n(零代码/零重定位/零DWARF常驻)"| PA["Phase A: 头部流式扫描与全局规划\n1. CAS 符号消解\n2. 并行 GC 裁剪\n3. 零载荷 1-WL Safe ICF\n4. 逆拓扑紧凑位图 IPRA + CertifiedBound 门禁\n5. Ext-TSP + CDSort 布局 & 精确 (vaddr, file_off) 定址"]
    PA -->|"只读全局地址表 + 存活计划\nftruncate 预分配输出 ELF"| PB["Phase B: 分窗并行 pwrite 重定位发射\n按窗口预算 chunk_budget 读一小批存活 Payload+Relocs\n-> 原地重定位 + IPRA 掩码/分支修补\n-> 无锁 disjoint pwrite -> 立刻 Arena reset / MADV_DONTNEED\n峰值载荷 RSS 严格 = O(T * chunk_budget)"]
    PA -->|"存活 CU / 地址映射表"| PC["Phase C: 独立单遍流式 DWARF 管线\n逐 CGU 流式读 Debug 段 -> 重定位行号/PC 范围\n-> 分片流式字符串去重 -> 顺序直出 .debug/.dwp 或 ELF 尾部\n零全量 DIE 树常驻 RAM"]
    PB --> OUT[("最终 ELF64 产物\n(与全内存路径 100% 比特一致)")]
    PC --> OUT
```

#### Phase A：轻量头部流式扫描与全程序决策（Zero Payload Resident）

1. **有界批次头部读取**：线程池每次仅打开/映射一小批 `CguProduct` 的前 `header_bytes`（典型仅几百字节至几 KB），解析出：`exports`、`imports`、`contracts`、各节区尺寸/对齐/标志、`section_content_digest: Digest256`（由后端在编译该 CGU 时预先对清零重定位洞后的字节流算好！）、精简重定位图拓扑 `(target_sym_idx, reloc_shape_hash)`、`bb_layout` 摘要及函数初始 `clobber_mask: u64` / `frame_bytes: u32`，随后立即 `munmap` / `MADV_DONTNEED` 释放页缓存，**绝不触碰 Payload 与 Debug 区域**！
2. **全内存路径同构的五项全程序优化（全部仅运行在紧凑 Header 元数据上）**：
   - **① 无锁 CAS 符号消解**：与 §1.2 完全相同的优先级全序；
   - **② 并行 Mark-Sweep GC**：仅沿 Header 内的紧凑引用边传播存活标记；
   - **③ 零载荷内容哈希 Safe ICF**：直接以 Header 预存的 `section_content_digest` 作为 Round 0 哈希，运行 §1.4 的 1-WL 并行迭代细化！**全程无需读取哪怕 1 字节机器码载荷**，即可得到与全内存 `mold` 完全等价的互模拟折叠分区！
   - **④ 自底向上紧凑位图 IPRA（Interprocedural Register Allocation）**：
     - 对存活 CGU 静态调用图运行 Tarjan SCC 缩点并按**逆拓扑序（Callee 先于 Caller）**分层并行推进；
     - 每个函数在内存中仅占 **16 字节**（`clobber_gp: u16`、`clobber_vec: u32`、`frame_bytes: u32`、`certified_bound: u32`、`flags: u16`——100 万个函数仅占 **16 MiB**！）；
     - 叶子私有函数向上传播其真实破坏寄存器位图（剔除未使用的 caller-saved 寄存器）；调用方据此收缩自身跨调用保存集合（减少无意义栈溢出与 `push`/`pop`）；
     - **单调帧上界硬门禁**：每个函数校验 `updated_frame_bytes <= certified_bound`（以及 SCC 闭合调用栈深检查），任何违反立即拒绝该优化或报错；
   - **⑤ 零反汇编 `Ext-TSP` + `CDSort` 与精确虚拟地址定址**：消费 Header 中的 `BbLayoutEntry` 摘要算出全部基本块/函数排布，确定每个存活节区、GOT/PLT 槽、`DT_RELR` 条目与 `.eh_frame` FDE 的精确 `(vaddr, file_off)`，冻结为只读全局定址表 `GlobalLayout`。

#### Phase B：预分配分窗并行 `pwrite` 重定位与即时释放（Chunked Streaming Relocate & Emit）

1. 主线程依据 `GlobalLayout` 调用 `ftruncate(out_fd, total_elf_size)` 一次预分配文件骨架，并写出 ELF Header、Program Headers（`PT_LOAD`/`PT_DYNAMIC`/`PT_TLS`/`PT_GNU_EH_FRAME`/`PT_GNU_RELRO`/`PT_GNU_STACK`）及小型合成表（`.got`/`.plt`/`.relr.dyn`/`.dynamic`）。
2. 将全部存活 CGU 按输出偏移划分为互不相交的流式窗口（Chunk），每个窗口的载荷字节上限受全局预算控制：
   $$B_{\text{chunk}} = \text{clamp}\!\left(\frac{\text{mem\_budget} - \text{PhaseA\_RSS}}{2 \cdot T},\; 4\text{ MiB},\; 64\text{ MiB}\right)$$
   由一个全局无锁 `AtomicUsize` 背压器守卫（线程通过 `Linear BudgetLease` 凭证申请额度，释放时自动归还）。
3. 每个工作线程循环拉取下一个 Chunk：
   - 申请 `BudgetLease` 并在线程局部可重置 `ChunkArena` 中读取本窗 CGU 的 Payload（机器码/数据）与详细重定位表；
   - 查只读 `GlobalLayout` 原地应用全部重定位、执行 `Ext-TSP` 块重排与跳转松弛、应用 IPRA 收缩后的寄存器保存掩码修补；
   - 通过无锁、区间互不重叠的 `pwrite(out_fd, slice, file_off)` 直接落盘（不依赖全局文件偏移锁！），同时对已写出的 1 MiB 块流式累加 Build-ID 哈希叶节点；
   - 立即 `ChunkArena.reset()` 并对输入文件映射执行 `madvise(MADV_DONTNEED)` 归还物理内存，销毁 `BudgetLease`。
4. **峰值载荷 RSS 严格有界**：任意时刻驻留内存的载荷字节严格不超过 $T \cdot B_{\text{chunk}} \le \frac{1}{2}\text{mem\_budget}$！

#### Phase C：独立单遍流式 DWARF / 调试段管线

在 Chromium 级大型二进制中，`.debug_info` / `.debug_line` / `.debug_str` / `.debug_rnglists` 常占总磁盘与内存的 **80%–85%**。Phase C 将其完全从主链接管线隔离：

- **单遍顺序流式写入**：按存活 CGU 确定性顺序逐个读取 `Debug` 分区（永不构建全程序 DIE 树！）；
- **轻量重定位修补**：仅查只读 `GlobalLayout` 将每个 CU 的 `DW_AT_low_pc`/`DW_AT_high_pc`、`.debug_line` 状态机 `DW_LNE_set_address` 与 `.debug_rnglists` 偏移回填为最终虚拟地址；
- **有界流式字符串去重（`.debug_str`）**：对短高频路径/类型名使用固定大小分片驻留缓存（超出预算的冷长字符串直接顺序追加，保证合法 DWARF 语义且内存恒定）；
- **双模式输出**：
  - **推荐默认（`Sidecar` 分离调试）**：单遍顺序直出至 `app.debug` / `.dwp`，主可执行文件仅在 `.gnu_debuglink` / `.note.gnu.build-id` 写入校验和；
  - **单文件内嵌模式**：从 `total_elf_size` 之后顺序 `pwrite` 追加非加载（non-`SHF_ALLOC`）调试节区与最终节区头表 `Shdr`。

### 4.3 形式化比特确定性证明（`Path 2 In-Memory == Path 3 Streaming` & `T=1 == T=N`）

**定理（三路径/多核比特确定性）**：对任意合法输入集合 $\mathcal{U}$ 与相同水合配置（非增量 Release 形态），无论线程数 $T \ge 1$ 取何值，也无论运行全内存并行路径（Path 2）还是有界内存流式路径（Path 3），最终输出 ELF 文件的每一个字节完全比特一致。

**分步归约证明（6 条不变量闭环）**：

1. **输入全序确定性**：所有输入 CGU 在启动阶段按 `CguAtomKey` 字典序规范排序并分配唯一确定性整数 `InputId` $\in [0, N)$，与文件系统遍历顺序和线程调度完全无关。
2. **符号消解交并律**：§1.2 的 CAS 胜者选择本质上是有限格上严格全序 $(\text{BindRank}, -\text{InputId})$ 的最大值归约 $\max$。因为 $\max$ 满足**交换律与结合律**，任意线程交错顺序产生完全相同的全局符号胜者表。
3. **GC 可达性单调不动点**：图可达性集合 $\text{Reach}(\text{Roots})$ 是单调算子的唯一最小不动点，与工作窃取 BFS/DFS 访问顺序无关；因此 Path 2 与 Path 3 产出完全相同的存活位图。
4. **1-WL Safe ICF 内容等价性**：
   - 在编译期预计算的 `section_content_digest` 与 Path 2 现场对同一规范字节流（重定位洞清零）+ 重定位形状列表计算的 BLAKE3 摘要在数学上恒等；
   - 每轮 1-WL 哈希按重定位偏移严格升序聚合邻域摘要，为纯确定函数；每个等价类按 `min(InputId, SecIdx)` 选定唯一代表元（Leader），故两路径折叠结果逐节区完全相同。
5. **IPRA 与布局确定性**：
   - IPRA 在确定性规范化的调用图 SCC 上按逆拓扑序计算（同一 SCC 内各节点对位图取不动点并集 $\bigcup$，满足交换结合律）；
   - `Ext-TSP` 与 `CDSort` 所有浮点/整数得分比较均带 `(ChainId_a, ChainId_b)` 确定性决胜键（Tie-Breaker），且优先队列弹出序唯一；因此两路径产出完全相同的 `GlobalLayout`（每个符号、节区、基本块与合成表的精确 `(vaddr, file_off)` 一字不差）。
6. **无重叠纯函数写入与确定性 Build-ID**：
   - 任意输出字节位置 $x \in [0, \text{total\_size})$ 仅归属唯一输出片段（或确定性零填充/对齐 `0x90`/`0x00` 间隙），其值仅是 `GlobalLayout` 与对应单 CGU 输入字节的纯函数；Chunk 切分边界仅改变 `pwrite` 的批次大小而不改变任何偏移 $x$ 的写入值；
   - Build-ID 按固定 1 MiB 物理文件块构建 2 层固定扇出 Merkle 哈希树，与并发块计算顺序无关。
   - **证毕**：$\forall x \in [0, \text{total\_size}),\ \text{Byte}_{\text{Path2}, T_1}[x] = \text{Byte}_{\text{Path3}, T_2}[x]$。 $\square$

---

## 5. ELF64 Linux x86-64 ABI、TLS 松弛、`.eh_frame`、极简 `_start` 与 C FFI 导入器

### 5.1 System V AMD64 psABI 核心 `R_X86_64_*` 重定位精确表

符号约定：$S$ = 符号最终虚拟地址，$A$ = `Elf64_Rela.r_addend` 有符号 64 位加数，$P$ = 重定位目标写入位置的虚拟地址，$G$ = 符号在 GOT 中的偏移，$GOT$ = GOT 基址，$L$ = 符号 PLT 入口地址，$B$ = 动态加载基址（load bias），$Z$ = 符号尺寸。

| 重定位名称 | 编号 (Dec / Hex) | 宽度 | 计算公式 | 溢出检查 / 松弛与语义 |
|---|---:|---|---|---|
| `R_X86_64_NONE` | `0` / `0x00` | — | 无 | 占位/忽略 |
| `R_X86_64_64` | `1` / `0x01` | `word64` | $S + A$ | 无溢出检查；PIE 下若指向本地符号需发 `R_X86_64_RELATIVE`（或并入 `DT_RELR`） |
| `R_X86_64_PC32` | `2` / `0x02` | `word32` | $S + A - P$ | 校验结果落在有符号 32 位 $[-2^{31}, 2^{31}-1]$ |
| `R_X86_64_GOT32` | `3` / `0x03` | `word32` | $G + A$ | 校验无符号/有符号 32 位；相对 GOT 基址偏移 |
| `R_X86_64_PLT32` | `4` / `0x04` | `word32` | $L + A - P$ | 静态本地目标可直接退化为 $S + A - P$（免 PLT 桩！） |
| `R_X86_64_COPY` | `5` / `0x05` | — | 运行时拷贝 | 非 PIE 主程序引用 `.so` 全局变量时的 Copy Relocation（Flurry 默认发 PIE 规避） |
| `R_X86_64_GLOB_DAT` | `6` / `0x06` | `word64` | $S$ | 动态加载器填充数据 GOT 槽 |
| `R_X86_64_JUMP_SLOT` | `7` / `0x07` | `word64` | $S$ | 动态加载器填充函数 `.got.plt` 槽 |
| `R_X86_64_RELATIVE` | `8` / `0x08` | `word64` | $B + A$ | PIE/DSO 内部基址重定位（优先压缩进 `DT_RELR`） |
| `R_X86_64_GOTPCREL` | `9` / `0x09` | `word32` | $G + GOT + A - P$ | PC 相对访问 GOT 槽（不可改写指令） |
| `R_X86_64_32` | `10` / `0x0a` | `word32` | $S + A$ | 校验无符号 32 位 $[0, 2^{32}-1]$（零扩展一致） |
| `R_X86_64_32S` | `11` / `0x0b` | `word32` | $S + A$ | 校验有符号 32 位 $[-2^{31}, 2^{31}-1]$（符号扩展一致） |
| `R_X86_64_DTPMOD64` | `16` / `0x10` | `word64` | TLS 模块 ID | 动态 TLS 描述符第 1 字 |
| `R_X86_64_DTPOFF64` | `17` / `0x11` | `word64` | TLS 块内偏移 $S + A$ | 动态 TLS 描述符第 2 字 |
| `R_X86_64_TPOFF64` | `18` / `0x12` | `word64` | 初始 TLS 偏移（负值） | IE 模型动态加载器填充 GOT 槽 |
| `R_X86_64_TLSGD` | `19` / `0x13` | `word32` | $G + GOT + A - P$ | General Dynamic (GD) TLS；支持松弛至 IE / LE |
| `R_X86_64_TLSLD` | `20` / `0x14` | `word32` | $G + GOT + A - P$ | Local Dynamic (LD) TLS；支持松弛至 LE |
| `R_X86_64_DTPOFF32` | `21` / `0x15` | `word32` | 块内 32 位偏移 | LD 模型下相对模块 TLS 块偏移；LD→LE 松弛后转为 `TPOFF32` |
| `R_X86_64_GOTTPOFF` | `22` / `0x16` | `word32` | $G + GOT + A - P$ | Initial Exec (IE) TLS；支持松弛至 LE |
| `R_X86_64_TPOFF32` | `23` / `0x17` | `word32` | $\text{tpoff}(S) + A$ | Local Exec (LE) TLS，相对 `%fs:0` 的负 32 位有符号偏移 |
| `R_X86_64_GOTPC32_TLSDESC` | `34` / `0x22` | `word32` | $G + GOT + A - P$ | TLSDESC 模型的 PC 相对 GOT 槽偏移 |
| `R_X86_64_TLSDESC_CALL` | `35` / `0x23` | — | 松弛锚点 | 标记 `call *(%rax)` 位置以支持 TLSDESC→LE/IE 松弛 |
| `R_X86_64_TLSDESC` | `36` / `0x24` | `word64[2]` | 动态描述符对 | `(resolver_fn, arg)` 16B GOT 对 |
| `R_X86_64_IRELATIVE` | `37` / `0x25` | `word64` | `indirect(B + A)` | GNU `IFUNC`（用于外部 C 库，如 `glibc` 多版本分发） |
| `R_X86_64_GOTPCRELX` | `41` / `0x29` | `word32` | $G + GOT + A - P$ | **可松弛** GOT 引用（无 REX）：本地符号可将 `mov` (`8B`) 改为 `lea` (`8D`)、`call *mem` (`FF 15`) 改为 `67 E8 rel32`、`jmp *mem` (`FF 25`) 改为 `E9 rel32 90` |
| `R_X86_64_REX_GOTPCRELX` | `42` / `0x2a` | `word32` | $G + GOT + A - P$ | **可松弛** GOT 引用（带 REX 前缀）：`48/4C 8B` (`movq foo@GOTPCREL(%rip), %reg`) → `48/4C 8D` (`leaq foo(%rip), %reg`)，直接消去一次内存间接访存！ |

### 5.2 x86-64 TLS 模型（Variant II）与链接期指令松弛

> **Flurry 语境说明**：按 [Proposal 0004](../../../docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)，Flurry 的代数效应与协程采用**零 TLS OSDC 架构**，不消耗 TLS 槽位；链接器完整实现 ELF TLS 协议以无损承载显式线程局部静态变量及外部 C FFI（`errno` 等）。

1. **Variant II 内存布局与负偏移公式**：
   - Linux x86-64 采用 **TLS Variant II**：线程指针 `%fs:0` 指向 TCB（Thread Control Block）头部，且 `%fs:0` 处存放指向自身的 64 位线性地址指针；主可执行文件的静态 TLS 块（`.tdata` + `.tbss`）紧贴放置于 **TCB 之前的负偏移地址区间**；
   - 设 `PT_TLS` 段的内存总大小为 $M = \text{p\_memsz}$、对齐为 $A_{\text{tls}} = \max(1, \text{p\_align})$，对齐后的静态 TLS 块总跨度为 $T_{\text{size}} = \text{align\_up}(M, A_{\text{tls}})$。符号 $S$ 在 `PT_TLS` 内的偏移为 $\text{off}(S)$，则其相对 `%fs:0` 的线程指针偏移恒为负值：
     $$\text{tpoff}(S) = \text{off}(S) - T_{\text{size}} \quad (< 0)$$

2. **链接期精确字节松弛表（依据 Ulrich Drepper *ELF Handling For Thread-Local Storage*）**：
   - **GD → LE（主可执行文件引用本地 TLS 变量，精确 16 字节原地覆写）**：
     ```text
     原 16B GD 指令序列:
       +0: 66 48 8d 3d <rel32>      ; data16 leaq x@tlsgd(%rip), %rdi   (R_X86_64_TLSGD @ +4, A=-4)
       +8: 66 66 48 e8 <rel32>      ; data16 data16 rex64 call __tls_get_addr@PLT (R_X86_64_PLT32 @ +12, A=-4)
     松弛后 16B LE 指令序列:
       +0: 64 48 8b 04 25 00 00 00 00 ; movq %fs:0, %rax                (9 字节)
       +9: 48 8d 80 <tpoff32>         ; leaq tpoff32(%rax), %rax        (7 字节，共 16 字节)
     ```
   - **GD → IE（主可执行文件引用外部 `.so` 中的 TLS 变量，精确 16 字节原地覆写）**：
     ```text
     松弛后 16B IE 指令序列:
       +0: 64 48 8b 04 25 00 00 00 00 ; movq %fs:0, %rax                (9 字节)
       +9: 48 03 05 <got_pcrel32>     ; addq x@gottpoff(%rip), %rax     (7 字节，共 16 字节)
     ```
   - **IE → LE（主可执行文件引用本地 TLS 变量，精确 7 字节原地覆写）**：
     - 若原指令为 `movq x@gottpoff(%rip), %reg`（`48/4C 8B modrm <rel32>`，7B），原地改写为 `movq $tpoff32, %reg`（`48/49 C7 C0+reg <tpoff32>`，7B）；
     - 若原指令为 `addq x@gottpoff(%rip), %reg`（`48/4C 03 modrm <rel32>`，7B），原地改写为 `leaq tpoff32(%reg), %reg`（`48/4D 8D 80+reg <tpoff32>` 或 `addq $tpoff32, %reg` `48/49 81 C0+reg <tpoff32>`，7B）。

### 5.3 `.eh_frame`、`.eh_frame_hdr` 与 Flurry OSDC 展开协同

- **CIE（Common Information Entry）**：`length: u32`（`0xFFFFFFFF` 时后跟 `u64` 扩展长度）、`cie_id: u32 = 0`、`version: u8 = 1`、augmentation 字符串（标准 `"zR\0"` 表示带长度前缀 + FDE 指针编码）、`code_align: ULEB128 = 1`、`data_align: SLEB128 = -8`、`ret_addr_reg: ULEB128 = 16`（x86-64 `rip`）、augmentation data 编码 `DW_EH_PE_pcrel | DW_EH_PE_sdata4`（`0x1B`）、初始 CFI 指令（`DW_CFA_def_cfa rsp, 8`；`DW_CFA_offset rip, -8`）。
- **FDE（Frame Description Entry）**：`length: u32`、`cie_pointer: u32`（距所属 CIE 起点的正回退字节距离，**绝非 0**）、`pc_begin: i32`（相对本字段地址的 PC 偏移）、`pc_range: u32`（函数字节长度）、CFI 字节流。
- **`.eh_frame_hdr`（由 `PT_GNU_EH_FRAME` 指向）**：4B 头 `(version=1, eh_frame_ptr_enc=0x1B, fde_count_enc=0x03[udata4], table_enc=0x3B[datarel|sdata4])` + `eh_frame_ptr: i32` + `fde_count: u32` + 按函数地址严格升序排列的 `fde_count` 对 `(initial_loc: i32, fde_addr: i32)`（全部相对 `.eh_frame_hdr` 起始地址编码，天然 PIC/PIE 无运行时重定位！）。
- **Flurry OSDC 展开表共存**：Flurry 代数效应取消与 `Drop` 展开主要通过轻量只读 `.flurry.osdc` 帧表（`OsdcUnwindFragment`）在栈池主栈 `S0` 上确定性执行，不依赖 C++ `__gxx_personality_v0`；`.eh_frame` 仅用于 GDB/perf 栈回溯与跨 C FFI 边界调试，保持极简零冗余。

### 5.4 极简 `_start`（零 `crt1.o`/`crti.o`/`crtn.o`）与 Linux x86-64 Syscall ABI

纯 Flurry 可执行文件彻底剥离系统 `crt*.o`，由 `flurry_rt` 以普通原子 `synthetic_unit` CGU 提供入口 `_start`：

1. **Linux 内核 `execve` 移交用户态时的精确初始栈布局（`%rsp` 保证 16 字节对齐）**：
   ```text
   高地址  ...
           auxv[k] = { AT_NULL (0), 0 }       -- Elf64_auxv_t { a_type: u64, a_val: u64 }
           auxv[0..k-1]                       -- AT_PHDR=3, AT_PHENT=4, AT_PHNUM=5, AT_PAGESZ=6,
                                              -- AT_BASE=7, AT_RANDOM=25, AT_SYSINFO_EHDR=33
           NULL (8B)
           envp[0..m-1]                       -- *u8 指针数组
           NULL (8B)
           argv[0..argc-1]                    -- *u8 指针数组
   %rsp -> argc (u64)                         -- 16B 对齐！注意不是通过 call 进入，所以 %rsp % 16 == 0
   ```
2. **极简 `_start` 精确机器指令序列（总计 36 字节，含末尾 2B `ud2` 陷阱守卫；核心入口主体 34 字节，零外部依赖）**：
   ```asm
   _start:
       xor   ebp, ebp                ; 31 ed             -- 按 SysV ABI 清零 rbp 标记最深栈帧终点
       mov   rdi, [rsp]              ; 48 8b 3c 24       -- arg1: argc
       lea   rsi, [rsp + 8]          ; 48 8d 74 24 08    -- arg2: argv
       lea   rdx, [rsi + rdi*8 + 8]  ; 48 8d 54 fe 08    -- arg3: envp（跨过 argv[0..argc] 与结尾 NULL）
       and   rsp, -16                ; 48 83 e4 f0       -- 防御性保证 call 前 rsp % 16 == 0
       call  __flurry_rt_entry       ; e8 <rel32>        -- 进入纯 Flurry 运行时入口，返回退出码于 eax
       mov   edi, eax                ; 89 c7             -- arg1: exit_code
       mov   eax, 231                ; b8 e7 00 00 00    -- SYS_exit_group = 231（终止全部线程）
       syscall                       ; 0f 05
       ud2                           ; 0f 0b             -- 不可达陷阱守卫
   ```
   *(注：若程序经由 C FFI 链接 `libc.so.6` 并需初始化 glibc TLS/stdio，则由 `luna_hydrate` 自动切换链接桩，仍无需调用外部 `cc`/`ld`)*。
3. **Linux x86-64 Syscall ABI 契约**：
   - 系统调用号放入 **`rax`**（常用：`SYS_read=0`, `SYS_write=1`, `SYS_mmap=9`, `SYS_madvise=28`, `SYS_exit=60`, `SYS_exit_group=231`, `SYS_arch_prctl=158`）；
   - 至多 6 个参数依次放入 **`rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`**（注意第 4 参是 **`r10`** 而非函数调用约定的 `rcx`！）；
   - 内核 `syscall` 指令必定破坏 **`rcx`**（保存返回 RIP）与 **`r11`**（保存 RFLAGS），其余通用寄存器（含 `rbp`, `rbx`, `r12`–`r15`, `rsp`）与向量寄存器均由内核保留；
   - 返回值在 **`rax`**；区间 `[-4095, -1]`（即 `0xFFFF_FFFF_FFFF_F001..=0xFFFF_FFFF_FFFF_FFFF`）表示 `-errno`。

### 5.5 外部 C FFI 导入器（`.o` / `.a` / `.so`）

当用户代码通过 `^attrs.ffi.link` 显式引入外部 C 产物时，`luna_hydrate.ffi_import` 负责将其规范化为统一的内部输入视图（绝不调用系统 `ld`）：

1. **`.o`（`ET_REL` 可重定位目标）**：
   - 校验 ELF 魔数 `7F 45 4C 46`、`EI_CLASS=2`（64-bit）、`EI_DATA=1`（Little-Endian）、`e_machine=62`（`EM_X86_64`）；
   - 解析 `SHT_SYMTAB`/`SHT_SYMTAB_SHNDX`（超过 65280 个节区时的扩展节索引）、`SHT_RELA`、`SHT_GROUP`（COMDAT 组按组签名符号在并行符号表中选唯一胜者，落选组成员节区整体丢弃）、`SHN_COMMON` 与 `STB_WEAK`。
2. **`.a`（AR 静态归档库）**：
   - 校验 8B 魔数 `!<arch>\n`（或瘦归档 `!<thin>\n`），每个成员前有 60B ASCII 头（名 16B / 时间 12B / UID 6B / GID 6B / 模式 8B / 大小 10B / 结尾 `` `\n `` 2B，成员边界按 2 字节偶对齐）；
   - 解析 GNU/SVR4 符号索引成员 `/`（大端 `u32` 符号数 + `u32` 成员偏移数组 + 空终止名表）及大归档 `/SYM64/`（大端 `u64`），以及长文件名表 `//`；
   - 采用 `mold` 解耦策略：按需提取满足当前未定义符号的成员（支持 `--whole-archive` 开关），并为成员分配确定性 `(archive_priority, member_offset)` 优先级序。
3. **`.so`（`ET_DYN` 共享库）**：
   - 定位 `PT_DYNAMIC` 段读取 `DT_STRTAB`、`DT_SYMTAB`、`DT_GNU_HASH`（或旧式 `DT_HASH`）与符号版本表 `DT_VERSYM`/`DT_VERDEF`；
   - 在输出 ELF 中合成 `PT_INTERP`（`/lib64/ld-linux-x86-64.so.2`）、`PT_DYNAMIC`（含 `DT_NEEDED`, `DT_SYMTAB`, `DT_STRTAB`, `DT_GNU_HASH`, `DT_RELA`, `DT_RELR`, `DT_FLAGS_1 = DF_1_NOW | DF_1_PIE`）、`.dynsym`/`.dynstr`/`.gnu.hash` 与 `PT_GNU_RELRO`（覆盖 `.dynamic`, `.got`, `.init_array` 并在重定位完成后由动态加载器 `mprotect` 为只读，达成 Full RELRO 安全加固）。

---

## 6. Flurry DOD 映射：`CguProduct`、`SymbolTable` 与流式分窗分配器

### 6.1 4 KiB `mmap` 对齐三分节 `CguProduct` 二进制磁盘格式

```text
CguProduct 磁盘布局（严格按 4 KiB 页对齐与三分节设计，支撑零载荷流式 Phase A！）:
+-------------------------------------------------------------------+
| [0..64)      CguFileMagicHeader                                   |
|              magic="FLCGU01\0", version, flags, header_bytes,     |
|              payload_off (4KiB align), payload_bytes,             |
|              debug_off (4KiB align), debug_bytes, digest256       |
+-------------------------------------------------------------------+
| [64..payload_off)   PHASE-A COMPACT HEADER (始终常驻读取的唯一区)  |
|   - ExportTable   (DiskHandle, SymHash, SecIdx, Off, Size, Flags) |
|   - ImportTable   (SymHash, NameSlice, BindKind)                  |
|   - SectionMeta   (Size, Align, Flags, ContentDigest256,          |
|                    RelocShapeDigest, PayloadSlice, RelocSlice)    |
|   - BbLayoutTable (24B/块: RelOff, Size, Succ0/1, Weight, Cold)   |
|   - IpraSummary   (ClobberGp: u16, ClobberVec: u32, FrameBytes)   |
|   - ContractTable (interface_match / certified_max_frame / ...)   |
+-------------------------------------------------------------------+
| [payload_off..debug_off)   PHASE-B PAYLOAD (仅在分窗发射时短暂读取) |
|   - Raw Machine Code / Rodata / Data Bytes                        |
|   - CompactReloc Array (16B/条: Off, TargetImportOrSec, Type, Add)|
|   - BranchPatchSites (Ext-TSP 块重排后的跳转指令位置/类型描述符)    |
|   - OsdcUnwindFragment & Compact .eh_frame FDE                    |
+-------------------------------------------------------------------+
| [debug_off..eof)           PHASE-C DEBUG (独立流式管线消费)         |
|   - DWARF .debug_line / .debug_info / .debug_str 片段              |
+-------------------------------------------------------------------+
```

### 6.2 核心 Flurry DOD 数据结构与 `DecideAllocErr` 流式分配器

```flurry
use luna_base.{Digest128, Digest256}
use luna_base.errors.deliver_domain_alloc;
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.sync.{AtomicOrdering, AtomicU64, AtomicUsize}
use soa_kit.SoaVec;

{- 紧凑 4B 句柄：全局符号、节区与函数内基本块 ID（完整 32 位域 + 类型化 `.invalid` 哨兵） -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum GlobalSymId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum GlobalSecId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum LocalBbId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

{- 条件跳转目标零 Niche 4B 句柄：同时编码热/冷属性，0b10../0b11.. 自动留作 ?BranchBbTarget niche -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum BranchBbTarget {
    hot:  0b00 (index: BitVec<30>),
    cold: 0b01 (index: BitVec<30>),
}

{- 1+31 位置无关磁盘句柄：持久化在 CguProduct 中，零进程局部地址/通道泄漏 -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum ProductSymRef {
    local_sec: 0b0 (idx: BitVec<31>),
    imported:  0b1 (idx: BitVec<31>),
}

{- 精确 24B 基本块布局摘要（零裸哨兵，?LocalBbId 与 ?BranchBbTarget 均为 4B）：直接驱动零反汇编 Ext-TSP -}
pub struct BbLayoutEntry {
    pub rel_off: u32,                    -- 相对所属函数载荷起始偏移 (4B)
    pub byte_size: u32,                  -- 块机器码字节数 (4B)
    pub exec_weight: u64,                -- PGO 采样权重或静态循环深度推断权重 (8B)
    pub succ_fallthrough: ?LocalBbId,    -- 直落后继块句柄（4B 零开销 niche，null 表示无）
    pub succ_branch: ?BranchBbTarget,    -- 条件跳转目标句柄（4B 零开销 niche，携带 hot/cold）
}

{- 精确 16B 零填充 IPRA 节点摘要：100 万个函数仅占 16 MiB RAM -}
pub struct IpraFnSummary {
    pub clobber_vec: BitVec<32>,  -- XMM/YMM/ZMM 破坏位向量 (4B)
    pub actual_frame_bytes: u32,  -- 本函数帧字节数 (4B)
    pub certified_max_frame: u32, -- 前端单飞反射签发的单调上界（0 表示无约束）(4B)
    pub clobber_gp: BitVec<16>,   -- 16 个 GPR 真实破坏位向量 (2B)
    pub flags: u16,               -- bit0=is_private_abi, bit1=has_indirect_call, bit2=is_recursive (2B)
}

{- 无锁 CAS 符号胜者打包字：[rank: 4 | inv_file_prio: 28 | sym_slot: 32] -}
pub struct LockFreeSymbolSlot {
    pub name_hash: u64,
    pub winner_word: AtomicU64,   -- 全核无锁 CAS 竞逐最高优先级胜者
    pub final_vaddr: u64,         -- Phase A 结束后冻结为只读
    pub got_slot_idx: ?u32,
    pub plt_slot_idx: ?u32,
}

impl LockFreeSymbolSlot {
    pub pure fn pack_winner(rank: u8, inv_file_prio: u32, sym_slot: u32) -> u64 {
        (rank'bitvec[0..4] ++ inv_file_prio'bitvec[0..28] ++ sym_slot'bitvec).as(u64)
    }

    pub fn try_claim(*self, rank: u8, inv_file_prio: u32, sym_slot: u32) -> bool {
        let cand = Self.pack_winner(rank, inv_file_prio, sym_slot);
        var cur = self.winner_word.load(AtomicOrdering.acquire);
        while true {
            if cand <= cur {
                return false;
            }
            self.winner_word.compare_exchange_weak(
                cur,
                cand,
                AtomicOrdering.acq_rel,
                AtomicOrdering.acquire,
            ) match {
                _! => return true,
                error e => cur = e.current(),
            }
        }
        false
    }
}

{- Phase B 有界内存流式背压凭证：impl Linear 静态强制每份预算必释放！ -}
pub struct BudgetLease where quote tracker: *MemoryBudgetTracker {
    pub bytes: usize,
}

impl Linear for BudgetLease<tracker> where quote tracker: *MemoryBudgetTracker {}

pub struct MemoryBudgetTracker {
    pub limit_bytes: usize,
    pub used_bytes: AtomicUsize,
}

pub enum HydrateErr {
    UndefinedSymbol,
    DuplicateStrongSymbol,
    CertifiedBoundViolated,      -- IPRA / 增量补丁突破前端签发栈帧上界
    RelocationOverflow,          -- R_X86_64_PC32 / 32 / 32S 超出位宽范围
    MemoryBudgetExhausted,       -- 单个原子 CGU 载荷本身超出硬预算上限
    InvalidElfHeader,            -- 外部 C FFI .o/.a/.so 格式损坏
    IncrementalSlackExhausted,   -- Wild 模式松弛池耗尽（触发上层无缝退化为全量重链）
    HydrationCycleDetected,      -- 水合图存在环依赖
}

{- 流式分窗复用竞技场：严格遵循运行时依赖 allocator 与 DecideAllocErr 零 AllocErr 范式 -}
pub struct StreamingChunkArena
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub buf: Vec<u8, .A = A, .allocator = allocator>,
    pub cursor: usize,
}

impl StreamingChunkArena<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn try_ensure_window(*self, needed: usize, max_chunk_bytes: usize) -> ![AllocErr, HydrateErr] void {
        if needed > max_chunk_bytes {
            return error HydrateErr.MemoryBudgetExhausted;
        }
        if needed > self.buf.capacity() {
            let grow = needed - self.buf.len();
            self.buf.try_reserve(grow)!;
        }
        self.cursor.* = 0usize;
    }

    pub fn ensure_window(*self, needed: usize, max_chunk_bytes: usize) -> !DecideAllocErr(alloc) !HydrateErr void {
        deliver_domain_alloc<alloc>(HydrateErr, self.try_ensure_window(needed, max_chunk_bytes))
    }

    pub fn reset(*self) {
        self.cursor.* = 0usize;
    }
}
```

### 6.3 内存与编译时复杂度总账

| 水合路径 | 峰值 RSS 复杂度 | 时间复杂度（$P$ 核） | 适用场景 |
|---|---|---|---|
| **Path 1（Dev `Wild` 增量热补丁）** | $O(|\text{StateIdx}| + |\Delta_{\text{dirty}}|)$ | **$O(|\Delta_{\text{dirty}}|)$（亚毫秒–数毫秒）** | 日常编码-调试-测试热迭代（配合 TPDE） |
| **Path 2（Release `mold` 全并行）** | $O(S_{\text{code}} + S_{\text{meta}})$（独立 DWARF 不常驻） | $O\big((S_{\text{code}} + |E_{\text{reloc}}|) / P\big)$ | 内存充裕机器的极限 Release 链接 |
| **Path 3（`--hydrate-mem-budget` 流式）** | **$O(|V_{\text{sym}}| + |V_{\text{sec}}| + T \cdot B_{\text{chunk}})$**（与代码/DWARF 总量完全解耦） | $O\big((S_{\text{hdr}} + S_{\text{code}} + S_{\text{debug}}) / P\big)$（顺序流式 I/O 友好） | 超大规模工程 / 8–16 GiB 普通开发机 / 零 OOM CI |

---

## 7. 经核实核心参考文献

1. Rui Ueyama. *mold: A Massively Parallel Linker*. Accepted to ASPLOS 2027 (`arXiv:2608.23228`) & `mold` Design Document (`docs/design.md`).
2. Alexander Schätzle, Martin Przyjaciel-Zablocki, Sven Skilevic, Georg Lausen. *Bisimulation Reduction of Large Graphs with MapReduce*（`mold` 1-WL 并行 ICF 哈希细化的理论来源）.
3. David Lattimore. *Designing Wild's Incremental Linking* & `wild` / `linker-diff` technical design documentation (`davidlattimore/wild`).
4. Han Shen, Krzysztof Pszeniczny, Rahman Lavaee, Snehasish Kumar, Sriraman Tallam, Xinliang David Li. *Propeller: A Profile Guided, Relinking Optimizer for Warehouse-Scale Applications*. ASPLOS 2023, DOI: `10.1145/3575693.3575727`.
5. Andy Newell, Sergey Pupyrev. *Improved Basic Block Reordering* (`Ext-TSP`). IEEE Transactions on Computers (TC) 2020, 69(12):1784–1794, DOI: `10.1109/TC.2020.2982888`.
6. Maksim Panchenko, Rafael Auler, Bill Nell, Guilherme Ottoni. *BOLT: A Practical Binary Optimizer for Data Centers and Beyond*（HFSort / CDSort 函数聚类对照基线）. CGO 2019, DOI: `10.1109/CGO.2019.8661201`.
7. H. J. Lu, Michael Matz, Milind Girkar, Jan Hubička, Andreas Jaeger, Mark Mitchell. *System V Application Binary Interface — AMD64 Architecture Processor Supplement (psABI)* (Relocation Types `R_X86_64_*`, `GOTPCRELX`/`REX_GOTPCRELX`, Stack/Syscall Conventions).
8. Ulrich Drepper. *ELF Handling For Thread-Local Storage* (Version 0.20, Variant II `%fs:0` Layout & x86-64 GD/LD/IE/LE Linker Relaxations).
9. Linux Standard Base (LSB) Core Specification & DWARF Debugging Information Format (Version 5) — `.eh_frame`, `.eh_frame_hdr`, `DT_RELR` (`SHT_RELR`) Relative Relocation Packing Specification.

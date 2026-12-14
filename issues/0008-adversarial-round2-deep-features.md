# Issue 0008: 对抗测试集第二轮深度特性强化报告（Pattern Enum / 多元素变体 / Packed & BitVec / 代数效应组合 / 错误集合组合 / 类型系统组合 / CMTT 表达式与模式边界）

- **日期**：2026-12-10
- **状态**：已收口（2026-12-14，`dev@990f1bc4` 补齐最后两项残余 `COMPTIME-23` 循环单洞链 CMTT 求值与 `TYPES-33` `Self` 运行时依赖环境传播，全量 718 项对抗套件中 0 `XFAIL`、0 `ERROR`）。
- **被测基线**：`dev@e8cd72a9`（独立 release 快照二进制 `/home/fin/luna/tmp/adversarial/bin/luna`，sha256 `98c3b0f426fdf7bd`，配套 sysroot 快照 `/home/fin/luna/tmp/adversarial/library`；原 Round-1 `e85d38ae` 快照已备份至 `bin/luna-e85d38ae` 与 `library-e85d38ae`）
- **新增用例规模**：新增 **103 个** 符合 Flurry 正式规范（`docs/` 与 `docs_chat_history/`）的深度自校验用例，测试集总规模由 `464` 扩充至 **`567` 个**（`advtest.py lint`：**0** 问题）。
- **新增用例实跑结果（`dev@e8cd72a9`）**：**47 PASS（深度特性组合回归守卫） / 56 XFAIL（覆盖 41 个新发现的深度特性缺陷，归并为 `BACKEND-15..23`、`TYPES-25..38`、`RESOURCES-22..29`、`COMPTIME-22..30`、`CLI-LIB-15` 共 41 项） / 0 FAIL / 0 ERROR**。
- **附带基线回归提示**：全量 567 用例对比 `e85d38ae` -> `e8cd72a9` 时，Round-1 的 208 项已知问题已有 **196 项转为 `XPASS`**（同时修复了 `comptime/115,130..133,144` 中 `meta.List.length()` -> `len()` 重命名导致的伪 `XPASS`/`FAIL`），但 `backend/034-comptime-splice-floats-aggregates` 与 12 个 `backend/gen-int-*` 在 `e8cd72a9` 上存在布尔局部变量（`i8`）进入 `and` 短路 `i1` PHI 节点的 LLVM 校验回归（`%and_res = phi i1 [ false, %letpat_ok_13 ], [ %load_1, %and_rhs_14 ]`）。

---

## 一、专项回答：CMTT 的 Pattern 侧开发了吗？现状与边界全景

通过核对 `docs/cmtt/patterns-and-arms.md`、`docs/cmtt/contexts-and-substitution.md`、`docs_chat_history/070-cmtt-01.md` 以及现行 FCU 编译器源码（`compiler/fcu_elab/src/cmtt_elab.rs:565-825`、`compiler/fcu_elab/src/patterns.rs:850-937`、`compiler/comptime_vm/src/cmtt.rs:245-350`、`body_ir::PatternFragment`、`semantic_pool::TermKey::CodePattern`）：

1. **已开发并跑通的 CMTT Pattern 与 Expr+Pattern 组合能力（已全部固化为 `PASS` 守卫，`comptime/183`..`201`）**：
   - **模式代码类型与局部 `const`**：`< Subject -| out1: T1, out2: T2 >`（内部 `TermKey::CodePattern { subject, context }`）与 `'<pattern>` 引用构造已接通；在 `const p: < ... -| ... > = '<...>;` 声明处已能校验缺失全部输出（`190`）、缺失部分输出（`191`）、输出绑定类型不匹配（`192`）与未声明多余输出（`193`）。
   - **多次卫生接入与输出重命名**：`let ~[left = first, right = second]<pattern> = ...` 与默认 `let ~<pattern> = ...` 可在同一函数内多次新鲜化绑定而不串号（`183`），重复目标绑定名 `~[a = same, b = same]<p>` 正确报 `[E5011]`（`194`）。
   - **CMTT Pattern + CMTT Expr 配对组合**：`let ~<pattern> = pair; ~<body>` 以及带 guard 的 `v match { ~<pat> => ~<body>, _ => 0u32 }` 均在 `native` 与 `reference` 双引擎跑通（`184`）。
   - **`comptime fn` 模式生成器与高阶组合**：返回 `< u32 -| n: u32 >` 的 `comptime fn` 模式生成器（含捕获冻结 comptime 阈值的 pattern guard）可直接作为实参传入接收模式代码的 `comptime fn` 表达式生成器 `build_matcher(p: < u32 -| n: u32 >, bonus: u32) -> < input: u32 |- u32 >` 并拼入 runtime `match`（`185`）。
   - **单洞约束、遮蔽卫生、同时端口交换、高秩拒绝与仿射所有权**：单 quote 内双 splice 拒绝 `[E2002]`（expr `188`、pattern `189`）、同时端口交换 `~[left = right, right = left]`（`186`）、局部同名遮蔽不篡改默认捕获（`187`）、经 `Any` 将模式代码拼入表达式位拒绝（`195`）、独立模式 guard 暗捕外部 runtime 局部变量拒绝 `[E7404]`（`197`）、rank-1 上下文放入代码类型拒绝 `[E2401]`（`198`）、复制代码句柄二次移动 `Once`/`Drop` 资源拒绝 `[E7402]`（`199`）、quote 内 `break` 跳出外层循环拒绝 `[E2002]`（`200`）、`comptime fn` 内构造 runtime quote 时方法分派选择 runtime trait 相（`201`）均已正常工作。

2. **本轮冲击暴露出的 CMTT Pattern / Expr 9 项关键缺口与 Soundness 漏洞（`COMPTIME-22`..`30`）**：
   - **`COMPTIME-28`（P0 Critical，100% Safe 代码任意指针伪造 `SIGSEGV`）**：`patterns.rs:851` 在处理模式接入 `OwnedPatternKind::CodeSplice` 时忽略 `_code_ty`，**完全未校验 `PatternFragment.subject_ty` 与被匹配主语 `scrutinee_ty` 是否一致**；写 `const p: < *u64 -| ptr: *u64 > = '<ptr>; let ~<p> = 4096u64; ptr.*` 直接通过 `check` 并在运行时解引用地址 `4096` 触发 **`SIGSEGV`（exit 139）**（`comptime/179, 180`）。
   - **`COMPTIME-26` / `COMPTIME-27`（P1 Soundness 绕过）**：在模式位拼接表达式代码 `let ~<'(1u32)> = 99u32;`（`177`）或非代码整数 `let ~<123u32> = 456u32;`（`178`）时，`patterns.rs:854-936` 在 `resolve_expr_code_handle` / `get_pattern` 失败后**静默回退为 `elab.body.pat_wild(span)`（通配符 `_`）**，无任何报错直接放行。
   - **`COMPTIME-29` / `COMPTIME-30`（P1 阶段边界绕过）**：用运行时条件选择编译期代码常量 `const code = if rt_flag { '(1u32) } else { '(2u32) }; ~<code>`（`docs/cmtt/any-and-code-evidence.md:108` 明确拒绝例，`181`）以及在 `comptime fn` 内执行 runtime 模式拼接 `let ~<p> = 42u32;`（`docs/cmtt/patterns-and-arms.md:30` 明确禁止，`182`）均被 `luna check` 静默放行。
   - **`COMPTIME-22`（Pattern Quote 端口映射未实现）**：`cmtt_elab.rs:570` 将 `subs` 形参写为 `_subs` 完全忽略，导致文档规定的 `const pat: < u32 -| out: u32 > = '[out = inner]<inner>;` 报错 `[E2404]`（`173`）。
   - **`COMPTIME-23`（循环单洞链组装有限自动机失败）**：按 `docs/cmtt/program-construction.md:68-144` 用 `while` 单洞链包装 DFA 分派器 `code = '(if state == src and byte == b { tgt } else { ~<previous> })` 时，`cmtt_elab.rs` 未把生成器循环内的 comptime 局部变量 `src`/`b`/`tgt` 冻结为常量，导致 `fcu_verify` 报 `error[E7404]: use of uninitialized local`（`174`）。
   - **`COMPTIME-24`（经 `Any` 传递代码见证被拒）**：`docs/cmtt/any-and-code-evidence.md:58-68` 正例 `const code: Any = keep('(value + 1i32)); ~<code>` 报 `[E2503] quoted code value cannot escape into an ordinary value`（`175`）。
   - **`COMPTIME-25`（Quoted arm / `quote fn` + `case` 分支未接通）**：`docs/cmtt/patterns-and-arms.md:493-507` 的 `quote fn command_value(case .reset)` / `(case .add(number))` 在 `check` 放行后未展开也未合成符号，在链接期报 `undefined reference`（`176`）。此外，`pattern_automata` 中模式 splice 目前以占位 `VariantTag("pat_splice:...")` 参与穷尽性分析（`patterns.rs:899`），尚不具备跨 splice 穷尽性证明能力。

---

## 二、七大深度特性域新发现的 P0 / P1 核心缺陷总表

### 2.1 P0（Critical）：安全代码内存破坏（`SIGSEGV` / Double-Drop / 资源泄漏）与静默误编译

| ID | 特性域 | 缺陷与根因定位 | 固化复现用例 |
|---|---|---|---|
| `COMPTIME-28` | CMTT 模式拼接 | `patterns.rs:851` 跳过模式 `subject_ty` 与主语类型统一，安全代码将 `u64(4096)` 绑为 `*u64` 解引用 **`SIGSEGV`（exit 139）** | `comptime/179`, `comptime/180` |
| `RESOURCES-23` | 模式 `as whole` + 仿射资源 | `{ payload: item } as whole` 未校验非 `Copy` 字段与整体绑定的所有权冲突，安全代码复制仿射对象并在运行时触发 **`Ticket` 双重析构（`drops=2`）** | `resources/139`, `resources/140` |
| `RESOURCES-29` | 代数效应早退 + `Drop` | Direct effect handler 分支执行跨函数 `return error ...` 时，先逆序之外析构外层 `Drop` 局部，展开内层后又**二次析构外层 `Drop` 局部（`drops=201030201` 而非 `30201`）** | `resources/148` |
| `RESOURCES-22` | 多元素 `enum` 变体 + `Drop` | 解构多元素枚举变体 `.pair(item, _) or .tagged(_, _, item)` 时，被 `_` 丢弃的未移出同变体兄弟 `Drop` 字段**永久泄漏（永不调用 `Drop`）** | `resources/138` |
| `RESOURCES-24` | 嵌套同名代数效应 | 内层 handler 分支调用同名外层效应 `read_number()#`（`docs/type/rows.md:91` 标准例）时，`llvm_emit.rs:4336` 未在执行分支期间切回 `prev_fn`，导致**无限自递归栈溢出崩溃（`exit -1`）** | `resources/141` |
| `RESOURCES-27` | 部分代数效应处理器转发 | 部分 handler `ask(true) => false` 遇到未匹配请求 `ask(false)` 时未向外层 `#ask` 转发，直接落入 `llvm.trap` 崩溃（`docs/.../algebraic-effect.md:95` 标准例） | `resources/145` |
| `BACKEND-16` | 多元素命名变体 & 结构体模式 | `.move_to { z: cz, x: ax, y: by }`、省略字段 `.move_to { z: cz }` 与 `let { magic: m, tag: t } = h;` 按**模式书写顺序**而非声明字段索引提取（`patterns.rs:566,669` + `llvm_emit.rs:5465,5499`），运行时静默读错异构字段（`u8`/`u32`/`u64` 错位污染） | `backend/038`, `backend/039` |
| `BACKEND-15` | Pattern Enum 定宽指令编码 | `nominals.rs:208` 将 `OwnedVariantKind::Pattern(_)` 与 `Const(_)` 一律抹成无载荷 `Unit`，RISC-V `ArithmeticInstruction` 构造、`'bitvec` 与字段匹配静默误编译 | `backend/037` |
| `BACKEND-19..22` | 范围 / 顺序计算 / 取反 / `BitVec` 模式 | 整数范围 `90..=99`（`patterns.rs:758`）、顺序计算 `v and (v < 0) is true`（`patterns.rs:774`）、结构取反 `not .ready({ value: true })` 与字面量位向量 `0b10101111`（`patterns.rs:938`）在 `BodyIr` 降为 `pat_wild` 或丢弃左部，**运行时无条件误命中首分支** | `backend/042`..`045` |
| `TYPES-28` | 多元素 `enum` 模式校验 | 枚举模式跳过位置变体元数校验（3 元变体写 `.items(a, b)`）、单元变体带载荷校验（`.quit(x)`）、未知字段名校验，且 `resolve_enum_variant`（`patterns.rs:1163`）在变体不存在（`if c is .purple`）时**静默回退到变体 0**！ | `types/114`..`117` |
| `TYPES-32` | 泛型错误行组合 | `exprs.rs:6001` 仅比较错误类型 `DeclId` 忽略泛型实参，无错误函数中仅 catch `TaggedErr<u8>` 而遗漏 `TaggedErr<u64>` 被静默放行 | `types/122` |
| `TYPES-35` | Normal-Form 类型模式 | `Array<'u32, len>` 无法绑定 `len`（`[E2201]`），而带候选守卫的 `TypePair<A, (B if A == B)>` 静默忽略守卫，对 `TypePair<u32, u64>` 错误算出 `true` | `types/125`, `types/126` |
| `TYPES-36` | `refines` 精化参数类型 | `fn accept_tuple(value: refines { Type.predicates.is_tuple(Itself) } Any)` 在调用点未校验精化谓词，直接放行 `accept_tuple(1u32)` | `types/127` |

### 2.2 P1 / P2（High & Medium）：深层组合语义缺口、LLVM/IIR 降码失败与标准库契约偏差

- **Pattern Enum / Enum Group / Custom `case` / Open Fn**：
  - `TYPES-25`：定宽/值编码/Symbol 编码 `enum` 缺少 `.base_type` 值域越界（`u8` 上 `= 256`）、位模式与常量重叠（`0xa5` vs `0xA (payload: BitVec<4>)`、重复 `.wire_ready`）及总位宽不一致（`u32` 上 33 位）检查（`types/107`..`110`）。
  - `TYPES-26`：层级枚举分组 `network.{ connected, received(u8), nested.{ stalled } }` 在 `hir_repr.rs:1383` 丢弃子变体并允许直接把组名 `Event.network` 当值构造（`types/111, 112`）。
  - `BACKEND-17` / `TYPES-27`：自定义 `case` 模式视图返回标量 `?Tuple<u32, u32>` 时在匹配处被当作枚举 tag 对结构体发非法 `icmp` 触发 LLVM 校验失败（`backend/040`）；返回借用 `str` 字段时被 `[E7304]` 误拒（`types/113`）。
  - `BACKEND-18` / `COMPTIME-25`：函数级模式 `open fn` 与 `quote fn` 的 `case` 分支未合成统一分派体，链接期报未定义符号（`backend/041`, `comptime/176`）。
  - `TYPES-29`：结构体模式字段 guard 允许前向引用声明顺序靠后的字段 `{ second: b, first: (a if b) }`（`types/118`）。
- **Packed Struct & BitVec 模式**：
  - `BACKEND-23`：嵌套 `^attrs.packed.bit` 结构体降为按字节对齐子结构的 LLVM `<{ <{ i1, i3 }>, i8, i4 }>` 而非紧凑 `BitVec<16>`（`i16`），导致 `'bitvec` 触发 LLVM `icmp` 类型错误且 `size_of` 含字节填充（`backend/046, 047`）。
  - `TYPES-30`：`BitVec` 分段模式 `0b1010 (low: BitVec<4>)` 未绑定子模式变量，且允许直接对普通 `u32`（未取 `'bitvec`）写 `0b...` 位模式（`types/119, 120`）。
  - `TYPES-31`：`^attrs.packed.bit` 误拒文档明确允许的 `char`、`f32` 与 POD `newtype` 字段（`types/121`）。
- **代数效应与错误集合深度组合**：
  - `RESOURCES-25`：`# { ... }` 处理多效应行中的单个效应后直接抹去结果类型的整个剩余效应行，导致外层链式 `# { ... }` 与双 prompt 限定 continuation 嵌套被 `[E2240]` 误拒（`resources/142, 143`）。
  - `RESOURCES-26`：同一 `# { ... }` 块内处理泛型效应的两个不同实例（`ask<u8>()` 与 `ask<u64>()`）在 `fcu_iir` 报 `unresolved-bound`（且 handler 分组与 TLS 全局仅按 `DeclId` 命名，忽略类型实参）（`resources/144`）。
  - `RESOURCES-28`：`effect enum` 操作组（`#Audit`）在效应行检查中未展开为子操作，且同时带 `#Effects` 与 `!Errors` 的函数（`-> #[try_read, scale] !InputErr u32`）无法用 `# { ... }` 处理效应（报 `[E2240]`）（`resources/146, 147`）。
  - `CLI-LIB-15`：`std.collections.Vec<T>.with_capacity` 硬编码返回 `!AllocErr Self` 而非 `!DecideAllocErr(allocator) Self`，违背默认分配器零 `AllocErr` 范式（`cli-lib/033`）。
- **类型系统与 PTC 深度组合**：
  - `TYPES-33`：运行时依赖类型 `NodeIndex`（`quote storage: lift *NodeStorage`）通过 `storage.*` 下标读取数组被 `[E2268]` 误判为编译期专有类型 `_`（`types/123`）。
  - `TYPES-34`：带前置 `defer` runtime 参数的 staged 函数 `select(false, 7u8, true, true)` 在特化后置 `defer Pick(second)` 时发生形参索引偏移（`expected Pick(u8), found true`）（`types/124`）。
  - `TYPES-37`：同一类型的两相 `impl` 与 `comptime impl` 对跨相共享关联类型给出不一致定义（`u32` vs `u64`）被静默放行（`types/128`）。
  - `TYPES-38`：`pure comptime fn` 的 `requires` 前置条件在具体编译期实参违约时（`next_checked_index(3, 4)`）未做检查（`types/129`）。

---

## 三、已验证通过并固化的 47 个深度特性组合回归守卫（`PASS`）

- **Packed Struct 与资源/模式组合**：`^attrs.packed.byte` 非对齐 `u8+u64+Drop+u32` 读写与单次析构（`backend/048`）、`^attrs.packed.bit` 结构体模式解构（`backend/049`）、紧凑结构体字段取指禁令与非 POD/安全强转拒绝（`types/130..133`）、多元素位置枚举变体前序字段 guard（`types/145`）、仿射结构体 `Copy` 字段观察配 `as whole` 整体移动（`resources/149`）。
- **代数效应与限定 Continuation 深度组合**：`^attrs.effects.direct_passing` 安装时单次求值（含 0 次与多次请求）及词法局部覆盖恢复（`resources/150, 151`）、限定 `Continuation` 三次挂起恢复后 `Drop`（`resources/152`）、放弃未恢复 `Continuation` 栈展开触发挂起帧 `Drop`（`resources/153`）、同名效应多层行不等价 `#[e] T != #[e] #[e] T`（`resources/154`）、部分效应缺失外层行拒绝（`resources/155`）、`Continuation` 仿射双移动拒绝 `[E7402]`（`resources/156`）。
- **错误集合类型与运行时依赖分配器组合**：错误行 5 条代数恒等式（幂等去重、交换律、嵌套展平、`![] T == T`，`types/134`）、3 错误行重排拓宽 + 部分消去 + 携带 `Drop` 载荷四路径精确析构（`resources/157`）、错误分支重抛同类错误与跨错误行翻译 `![ErrA, ErrC] -> ![ErrB, ErrC]`（`types/135, 136`）、后置 `catch` 绑定完整 `!RetryErr T` 循环重试与转发（`resources/158`）、有状态 `.use(handler)` `HandleError` 多错误行部分消去（`types/137`）、`DecideAllocErr(allocator)` + `!DomainErr` 在默认分配器零 `AllocErr` 与 4 字节 `FixedBufferAllocator` OOM 间的完整切换（`types/138`）、`![ErrA, ErrB] ?u32` 交错传播与消去（`types/139`）。
- **类型系统与 CMTT Expr + Pattern 组合**：运行时依赖不同存储实例身份隔离 `NodeIndex<first.ref> != NodeIndex<second.ref>`（`types/140`）、`defer` 非 `Type` 域拒绝（`types/141`）、两相 trait `^comptime_phase` + 共享 `assoc` 双相调用与缺相拒绝（`types/142, 143`）、计算型 `meta.List<Type>` 驱动 `Tuple<.Es = ...>`（`types/144`）、以及全部 19 个 CMTT Expr/Pattern 配对组合、高阶生成器、卫生替换、单洞与阶段/所有权边界守卫（`comptime/183..201`）。

# Issue 0011: 对抗测试集第三轮强化报告——近期提交（`e8cd72a9..36671795`）复杂多特性交叉脆弱性审计

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-11
- **被测基线**：`dev@36671795`（独立 release 快照 `/home/fin/luna/tmp/adversarial/bin/luna` 及 `bin/luna-36671795`，配套 sysroot 快照 `/home/fin/luna/tmp/adversarial/library`；历史快照 `bin/luna-9384fa67`、`bin/luna-e8cd72a9`、`bin/luna-e85d38ae` 均完整保留）
- **存量守卫升级**：Round-1 与 Round-2 原有 599 个用例中，此前标记 `@known` 的 **264 个用例在 `dev@36671795` 上已全部修复（`XPASS`）**，已同步升级 `^attrs.layout.{base_type,width,discrete_tag}` / `builtin.mem.size_of(T)` 最新语法并剥离已解决的 `@known`，使全部 **599 个存量用例升级为主动 `PASS` 回归守卫**。
- **第三轮新增规模**：针对近期密集落地的复杂特性及其正交交叉边界（`inline effect` 与 Evidence Passing ABI `071e810d`、`fcu_verify` 内存效应／可达性／别名／闭包与效应重入 `ae79c794` / `9384fa67` / `36671795`、`Linear` 精确一次资源 `bf18e77d`、`OptionCase` 生态位布局 `26ccc5e3`、七大模式协议视图 `4adcd6c2`、`ImplicitPassing` 与 `TryVariadicCollector` `79c8cf05`、双变参与 C-ABI 函数指针／变参／结构体 `5138a116` / `434aaf0c`、`.dst true` 跨元素 pattern enum 与 `'dst_deref` `afc9372a`、接收者自动适配 `2a594103`、显式 `comptime T: Type` + 运行时依赖分配器 `505d92c4`、并行单态化与 `.flimg` 热缓存 `61e9ffb1`），新增 **60 个**自校验多特性组合用例（`--tag round3`），测试集总规模由 `599` 扩充至 **`659` 个**。
- **全量实跑结果（`dev@36671795`）**：
  - `python3 tmp/adversarial/advtest.py lint`：**659 cases, 0 with problems**
  - `python3 tmp/adversarial/advtest.py run -j 2`：**635 PASS / 24 XFAIL / 0 FAIL / 0 XPASS / 0 ERROR**（总耗时 `44.0s`；其中 Round-3 新增 60 例为 **36 PASS 多特性回归守卫 + 24 XFAIL 覆盖 18 项新发现的深层缺陷** `BACKEND-24..29`、`RESOURCES-30..40`、`TYPES-39`）。

---

## 一、核心发现总览：复杂多特性正交组合暴露的 18 项脆弱性缺陷

近期的多个专项修复提交在**单一特性正向路径**上工作良好，但在与其他语言机制（间接调用／捕获闭包、非局部控制流 + `Drop`、协议视图 + 拥有型主语、生态位可选 + 元组／`Drop`、容器下标协议 + 可达性、结构体嵌套枚举／指针包装 + 别名重入）正交交叉时，暴露出系统性的**契约断层**。

### 1.1 P0（Critical）：100% Safe 代码内存安全绕过（UAF / 悬垂栈指针逃逸 / `SIGSEGV`）与静默误编译（12 项）

| ID | 交叉特性域 | 现象与源码级根因定位 | 固化复现用例 |
|---|---|---|---|
| `RESOURCES-33` | `Index` 协议 × `Array` / `Slice` / `Vec` × 可达性 | `builtin.protocols.ops.Index`（`ops.fl:72`）声明返回 `&Self.as(Index<Idx>).index_view(self) *Output`，但 `Array.index`（`array.fl:424`）、`Slice.index`（`slice.fl:1410`）与 `Vec.index`（`vec.fl:1157`）均写为无限定 `-> *T`，且编译器未校验 `impl` 方法对 trait 返回可达性限定的保持。结果 `a[0usize]` / `v[0usize]` 的 `DepSet` 为空：**3 行纯 Safe 代码即可将局部栈数组或局部已释放 `Vec` 的裸 `*u64` 悬垂指针直接 `return` 出函数（`exit 0`）**！ | `resources/197`, `resources/198` |
| `RESOURCES-34` | 结构体字段赋值 × `enum` 变体指针 × `36671795` | `36671795` 在 `ExprView::AssignPlace`（`compiler/fcu_verify/src/memory_effects.rs:2065`）仅检查根局部变量 `state.nodes[nid].is_enum`（`place.root` 是外层 `struct EnumHolder`，非 `enum`！），且对无 `Drop` 的标量载荷 `enum` 不递增 `interior_generation`。通过 `holder.e.ref match { .big(p) => ... }` 取得 `*u64` 后覆写 `holder.e = MyEnum.small(7u8)` 仍读取 `p.*` 被静默放行（`exit 0`）。 | `resources/199` |
| `RESOURCES-35` | 传值指针包装 `struct` × 不透明有副作用闭包 × `36671795` | `36671795` 在闭包重入失效逻辑（`memory_effects.rs:3672-3681`）仅对 `type_is_pointer(p_ty)` 的直接指针形参失效，漏掉**按值传入但内部含指针字段的聚合形参**（如 `struct StrPtrBag { s: *String }`）。`let v = bag.s.as_str(); cb(); v.len()` 在 `cb` 重入扩容释放 `s` 时被静默放行（Safe UAF，`exit 0`）。 | `resources/200` |
| `RESOURCES-31` | 跨形参容器指针 `*Vec<u64>` × 元素指针 `*u64` × `9384fa67`/`36671795` | `type_contains_aliasing_subobject`（`memory_effects.rs:6013-6090`）仅递归检查按值子对象并在 `Pointer` 处停止；未声明 `separated(v, elem)` 时，`fn f(v: *Vec<u64>, elem: *u64)` 执行 `v.clear(); v.push(...); elem.*`（调用点传入 `v.ref` 与带完整 provenance 的 `v.as_slice().get_ref(0)`）被静默放行（Safe UAF，`exit 0`）。 | `resources/193` |
| `RESOURCES-32` | 未处理非纯代数效应 × `*Vec<u64>` 形参切片视图 × `9384fa67` | `fn f(v: *Vec<u64>) -> #[external_hook] usize { let sl = v.as_slice(); external_hook()#; sl.len() }` 中外层调用者的 handler 可重入清空 `v`，但 `memory_effects.rs:752, 3097-3113` 的未处理效应失效分支（Case 2）未对外部形参视图生效（`exit 0`）。 | `resources/196` |
| `RESOURCES-36` | `.dst true` 跨元素枚举 × `'dst_deref` × `unsafe` & `outcomes` (`afc9372a`) | 对裸指针 `p: *VarFrame` 执行 `p'dst_deref` 在无 `unsafe` 块的普通安全函数中直接放行，且不记录 `read(p)` 内存效应，甚至可在声明 `outcomes empty_effect()` 的函数中任意解引用裸指针（`exit 0`）。 | `resources/201` |
| `BACKEND-24` | Evidence Passing ABI × 函数指针 / 捕获闭包 (`071e810d`) | 直接调用有效应函数会追加 Evidence Passing ABI 槽位（`(fn_ptr, ctx_ptr)` 或 `direct_passing` 值），但 `compiler/fcu_iir/src/llvm_emit.rs:3570-3697` 的 `CallIndirect` 完全未传递证据实参；经函数指针 `fn(u32) -> #[ask] u32`、`direct_passing` 函数指针或捕获外层变量的效应闭包 `\|x\| -> #[ask] u32` 调用时寄存器错位，运行时直接崩溃（`exit -1` / `SIGSEGV`）。 | `backend/050`, `backend/051`, `backend/052` |
| `BACKEND-25` | `inline effect` 消去 × 部分处理器外层转发 (`071e810d`) | `compiler/fcu_iir/src/inline_effects.rs:329-339` 无条件消去所有 `inline effect` handler，遇到部分匹配处理器（如内层 `ask(true) => false`、外层 `ask(v) => not v`）时将未匹配分支直接降为 `llvm.trap` 而非向外层转发，运行时触发非法指令崩溃（`exit -1`）。 | `backend/053` |
| `RESOURCES-30` | `inline effect` 消去 × `return` / `resume` / 带标签 `break` × `Drop` (`071e810d`) | `inline_effects.rs` 内联展开 handler 分支时绕过了 `Drop` 清理链：① handler 分支早退 `return` **跳过全部内层与外层 `Drop` 析构（`drops=0` 而非 `30201`）**；② 循环内 handler 分支执行 `resume` 跳过分支内 `Drop` 局部，执行 `break outer` 跳过被内联效应函数体内活跃的 `Drop` 局部（`drops=3010301020199` 而非 `2030102030102030199`）。 | `resources/191`, `resources/192` |
| `BACKEND-26` | `OptionCase` 生态位可选 × `Tuple` 相等比较 (`26ccc5e3`) | `Tuple<u32, ?Idx32> == Tuple<u32, ?Idx32>`（`Idx32` 实现 `builtin.OptionCase`）在 `llvm_emit.rs` 对聚合类型直接发出非法 `icmp eq { i32, i32 }`，触发 LLVM module verification 失败。 | `backend/054` |
| `BACKEND-27` | `TryVariadicCollector` × 自定义分配器 OOM × `Drop` 实参 (`79c8cf05`) | 向 `FixedBufferAllocator` 支撑的 `...items: Vec<DropItem, ...>` 收集第 3 个 `Drop` 实参触发 `AllocErr.OutOfMemory` 时，程序未按契约逆序析构已求值实参并返回错误，而是直接触发 **`SIGSEGV`（`exit 139`）**。 | `backend/055` |

### 1.2 P1 / P2（High / Medium / Low）：资源泄漏、线性类型绕过、降码校验失败与诊断泄漏（6 项）

| ID | 交叉特性域 | 现象与源码级根因定位 | 固化复现用例 |
|---|---|---|---|
| `RESOURCES-37` | `Linear` 精确一次消费 × 代数效应早退 / 短路逻辑与闭包 (`bf18e77d`) | `affine_cleanup.rs` 的 `Linear` 检查存在两条控制流绕过：① 外层持有未消费 `Linear` 局部时，内层 direct effect handler 分支执行非局部 `return` 直接丢弃该 `Linear` 值（`exit 0`）；② 捕获 `Linear` 变量的闭包仅放在短路与右侧 `cond and cl()`（`cond == false` 时永不执行），仍被判定为“已由闭包消费”放行（`exit 0`）。 | `resources/202`, `resources/203` |
| `RESOURCES-39` | `MapPatternView` / `StructPatternView` × 按值传入的 `Drop` 主语 (`4adcd6c2`) | 两种观察型协议视图均以 `*self`（`PatView::Observe`）借用检查主语而不移出所有权，但对按值传入的 `Drop` 主语匹配结束后**永不调用 `Drop`（`drops=0`）**。 | `resources/205`, `resources/206` |
| `RESOURCES-40` | `OptionCase` 生态位可选 × `Drop` 类型及外层 `struct` (`26ccc5e3`) | 同时实现 `Drop` 与 `builtin.OptionCase` 的 `NonZeroHandle`（`0` 为 `null`）放入 `?NonZeroHandle` 或 `struct Holder { opt: ?NonZeroHandle }` 时，`Some` 值离开作用域**永不调用 `Drop`（`some_drops=0, nested_drops=0`）**。 | `resources/207` |
| `BACKEND-28` | 接收者自动适配 × 二级指针 `**T` 调用按值 `Copy` `self` 方法 (`2a594103`) | `pp: **BoxVal` 调用 `*self` 方法 `pp.bump(...)` 正常，但调用按值 `Copy` 方法 `pp.read_val()` 时只解引用一层，将 `ptr`（`*BoxVal`）传给期望 `{ i32 }` 的形参，触发 LLVM module verification 失败。 | `backend/056` |
| `BACKEND-29` | 显式 `comptime T: Type` × `where W` × 运行时依赖 `ArenaAllocator` × `Drop` (`505d92c4`) | `fn box_roundtrip(comptime T: Type, val: T, extra: W) -> T where W` 内用 `Box<T, .A = ArenaAllocator, .allocator = arena.ref>` 往返拆箱返回 `Drop` 类型 `T` 时，单态化／清理降码丢失返回值的 `Drop` 胶水（`val=42 drops=0` 而非 `99`）。 | `backend/057` |
| `TYPES-39` | `(do { ... })` 块表达式 × `# { ... }` 效应处理器 | `(do { let a = step()#; a + 2u32 })# { step() => 40u32 }` 中 `do` 块丢失向上传播的 `#step` 效应行，报 `[E2240] effect handler requires an effectful computation operand, found u32`。 | `types/146` |
| `RESOURCES-38` | `Linear` 诊断 `E7409` (`bf18e77d`) | `36671795` 已清理 `E7403` 的内部槽位号，但 `E7409` 仍输出 `linear value %0 of type MustCommit is discarded...`，泄漏内部 `%0` 编号。 | `resources/204` |

---

## 二、已验证通过并固化的 36 个复杂多特性组合回归守卫（`PASS`）

除上述 24 个 `XFAIL` 用例外，本轮同时将以下 **36 个高复杂度跨特性正向／负向契约**固化为永久 `PASS` 守卫（均在 `native` + `reference` 双引擎或 `-O0`/`-O3`／冷热缓存双路径验证通过）：

1. **代数效应内联消去与 Evidence Passing ABI 行重排**：带状态形参的嵌套 `inline effect`（`backend/058`）、内层 handler 分支调用外层同名 `inline effect`（`backend/059`）、混合两个 `Direct` 效应与一个 `DirectPassing` 效应在三层调用链中的效应行顺序重排（`backend/060`）。
2. **`OptionCase` 生态位布局与泛型／派生组合**：非零哨兵 `0xFFFF_FFFF`（区分 `0u32` `Some` 与 `null`）及嵌套 `??Idx32`（`backend/061`）、跨泛型单态化函数的 `OptionCase` 传递（`backend/062`）、含 `?Idx32` 字段的 `struct` `derive Eq`（`backend/063`）、多字段结构体 `derive builtin.OptionCase` 全零空值生态位（`backend/064`）。
3. **跨字节 `.dst true` Pattern Enum 与布局持久化**：UTF-8 1~3 字节变长码点 `.dst true` 跨字节解码（`backend/065`）、非前缀自由冲突编码静态拒绝（`types/149`）、`discrete_tag` 纯常量枚举布局（`backend/066`）、层级分组 pattern enum 整组与叶子匹配（`backend/067`）、跨包冷构建 vs 增量热挂载 `.flimg` 缓存对 `pattern enum` + `OptionCase` + `inline effect` 的位级一致性（`cli-lib/034`）。
4. **C-ABI FFI 函数指针、变参默认提升与结构体布局**：间接 C 变参函数指针 `snprintf` 的 `i8/u8 -> i32/u32` 与 `f32 -> f64` 默认参数提升在 `-O0`/`-O3` 下的一致性（`backend/068`）、`^attrs.abi(.c) struct` 精确偏移／对齐与 `^attrs.packed.byte` 对比（`backend/069`）、C-ABI 与原生函数指针类型混用拒绝（`types/150`）、`^attrs.abi(.c) unsafe fn` 安全区调用拒绝（`types/151`）。
5. **七大模式协议视图与双变参／隐式传参元编程组合**：链式 `ConcatPatternView` 前后缀回溯（`backend/070`）、自定义 `RangePatternView` 五种范围形态全覆盖（`backend/071`）、`EndlessListPatternView` 固定长度无 `...rest` 拒绝（`types/147`）、`StructPatternView` `FieldType -> NoReturn` 未知虚拟字段拒绝（`types/148`）、`ImplicitPassing` 跨直接／泛型／嵌套调用传递真实调用点行号与函数名（`comptime/202`）、双变参位置默认参数 + 扩展属性块路由（`comptime/203`）与 `..._ignore: Tuple<>` 拒绝位置实参 `[E2267]`（`types/152`）、编译期 `for x in meta.List` + `MapPatternView` + `ComptimeListPatternView` 组合流水线（`comptime/204`）。
6. **`fcu_verify` 内存效应、参数化可达性与 `Linear` 边界守卫**：`*Holder` vs `*Vec<u64>` 子字段 `clear` 别名拒绝 `[E7302]`（`resources/194`）、`*Array<Vec<i32>, 2>` vs `*Vec<i32>` 经 `arr.first()` 跨形参别名拒绝 `[E7302]`（`resources/195`）、`Array<Slice<u64>, 1>` 包装切片视图跨效应重入清空拒绝 `[E7302]`（`resources/208`）、指针篡改局部布尔门控绕过条件 `outcomes` 拒绝 `[E7301]`（`resources/209`）、局部栈指针经 `Box<*i32>` / `TryVariadicCollector` `Vec<*i32>` / 泛型 `Wrap<*i32>` 逃逸拒绝（`resources/210, 215, 216`）、`requires separated(v, elem)` 对 `v.ref` 与 `v.as_slice().get_ref(0)` 违约拒绝 `[E7307]`（`resources/217`）、`Linear` 跨捕获 continuation 效应／枚举 guard 失败落入 `_`／装入仿射 `Box<T>` 全部静态拒绝（`resources/211..213`）、接收者自动适配在右值临时 `Drop` 结构体上的单次析构（`resources/214`）。

---

## 三、复现与回归验证命令

```bash
# 1. 校验全部 659 个对抗用例指令合法性
python3 tmp/adversarial/advtest.py lint

# 2. 单独运行第三轮新增的 60 个复杂多特性组合用例（约 4.6s）
python3 tmp/adversarial/advtest.py run -j 2 --tag round3

# 3. 全量运行 659 个对抗用例（约 44s）
python3 tmp/adversarial/advtest.py run -j 2

# 4. 复现任意单个已知问题（例如 RESOURCES-33 / BACKEND-24）
python3 tmp/adversarial/advtest.py run --issue RESOURCES-33 -v
python3 tmp/adversarial/advtest.py run --issue BACKEND-24 -v
```

---

## 四、Round 4 回归验收（`36671795 -> 882576a2`）与二阶残余缺陷深挖

在 `4382bf22`、`d593f073`、`882576a2` 三个修复提交落地后，已更新独立快照至 `dev@882576a2` 并执行完整差分回归与源码级二阶冲击：

1. **Round 3 全部 18 项问题（24 个 `XFAIL` 用例）修复确认**：
   - `advtest.py run -j 2 --compare` 显示 **`24/24` 全部由 `XFAIL` 转为 `XPASS`，且原有 635 个 `PASS` 守卫 `0` 回归**；已剥离这 24 个用例的 `@known` 将全部 **659** 个前序用例升级为主动 `PASS` 回归守卫。
2. **针对三个修复提交本身的二阶边界审计（新增 20 个 `--tag round4` 用例，总规模 `659 -> 679`）**：
   - 全量实跑：`python3 tmp/adversarial/advtest.py run -j 2` -> **`671 PASS / 8 XFAIL / 0 FAIL / 0 XPASS / 0 ERROR`**（`lint` 0 问题，耗时 `45.5s`）。
   - **12 个二阶机制验证通过并固化为 `PASS` 守卫**：`%c fn(u32) -> #[ask] u32` 高阶闭包 Evidence Passing ABI（`backend/072`）、`Array<?Idx32, 2>` 与 `?Tuple<u32, ?Idx32>` 相等比较（`backend/073`）、独立函数内 `Holder { opt: ?NonZeroHandle }` 的 `OptionCase + Drop`（`resources/225`）、`ConcatPatternView` / `Slice` 子切片下标 / `ListPatternView` `[_, ...rest]` 局部逃逸拒绝（`resources/226, 227, 233, 234`）、`ListPatternView` 按值 `Drop` 主语单次析构（`resources/230`）、`Linear` 短路 `or` / 可中止 `Direct` 效应 / `may_fail()!` 错误传播早退拒绝 `[E7409]`（`resources/228, 231, 232`）、`pure fn` 外源指针 `'dst_deref` 违反 P4 拒绝 `[E7501]`（`resources/229`）。
   - **新挖出三个修复提交中的 5 项二阶残余漏洞（8 个 `XFAIL` 用例）**：
     - **`RESOURCES-41`（Critical，`d593f073` 漏修 `Continue`）**：`compiler/fcu_iir/src/inline_effects.rs:2605-2627` 在 `Break(l)` 补入了被内联效应函数的 `callee_drops`，但**遗漏了紧邻的第 2627 行 `Continue(l)`**；`inline effect` handler 分支执行 `continue outer;` 时跳过被内联效应函数体内活跃的 `Drop` 局部（`resources/218`）。
     - **`RESOURCES-42`（Critical，`4382bf22` 跨形参容器元素失效三处绕过）**：`pointer_kill_buffer_invalidates_target_slot`（`compiler/fcu_verify/src/memory_effects.rs:6188-6209`）存在三处 Safe UAF 盲区：① 仅扫 `p_inner` 的泛型 `Nominal.args`，漏掉非泛型包装 `*Holder`（含 `buf: Vec<u64>`）vs `*u64`（`resources/219`）；② 第 6194 行 `if types_directly_may_alias(p_inner, q_inner, true) { return false; }` 把 `q_inner = u8` 当作裸字节通配符返回 `true`，反而导致 **`*Vec<u8>` vs `*u8` 直接返回 `false` 失效**（`resources/220`）；③ 第 6194 与 6204 行跳过 `Bound`/`Rigid`，导致**泛型 `fn f<T>(v: *Vec<T>, elem: *T)` 未递增 `elem` 槽位 `generation`**（`resources/221`）。
     - **`RESOURCES-43`（Critical，`4382bf22` 未处理非纯效应漏掉传值指针包装 `struct` 与外源 `*Enum` 布局指针）**：`memory_effects.rs:3215-3235` 仅匹配直接 `TermData::Pointer(inner)` + `type_may_own_drop_resource(inner)` 且未调用 `invalidate_layout`，导致 `bag: StrPtrBag { s: *String }` 的 `bag.s.as_str()`（`resources/222`）及无 `Drop` 的 `e: *MyEnum` 变体载荷指针 `p: *u64`（`resources/223`）跨 `external_hook()#` 的 Safe UAF 被放行。
     - **`RESOURCES-44`（Critical，`882576a2` 局部聚合部分通配符解构泄漏 `Drop` 字段）**：`compiler/fcu_iir/src/lower.rs:2920` 仅特判了顶层 `PatView::Wild`（`let _ = local;`），而对局部元组／结构体的部分通配符解构 `let (_, kept) = tup;` 与 `let TicketPair { a: _, b: kept_b } = sp;` 将原局部整体标为已移出，**永久泄漏被 `_` 丢弃的 `Drop` 兄弟元素／字段**（输出 `tup_drops=22 struct_drops=44` 而非 `2211` / `4433`，`resources/224`）。
     - **`TYPES-40`（Medium，`d593f073` `do` 块内函数调用效应未收集）**：`collect_body_unhandled_effects`（`compiler/fcu_elab/src/exprs.rs:5695-5848`）仅收集直接 `ExprView::EffectRequest`，未收集 `ExprView::Call` 的被调函数 `Computation` 效应行，导致 `(do { let a = call_ask(10u32)#; a + 1u32 })# { ask(v) => ... }` 仍报 `[E2240]`（`types/153`）。

---

## 五、Round 5 最新提交复查（`882576a2 -> 8ed04491` + 工作区修改）

对 `882576a2` 之后新合入的提交链（`8b88f2c9` `async effect` 与 `async_rt`、`252d444f` Proposal 0002 `meta.runtime.invoke`、`a576437e..8ed04491` `vk_kit`/`wgpu_kit`/`silver_*`、`0fa5237e` `ExtendedVariadicCollector` 与记录谓词修复，以及工作区未提交的 `library/builtin/numeric/bitvec.fl` 等改动）完成全量复查与增量冲击：

1. **存量 679 用例差分结果（`882576a2 -> 8ed04491-dirty`）**：
   - **原有 671 个 `PASS` 守卫 `0` 回归**。
   - **Round 4 的 5 项二阶问题（8 个 `XFAIL`：`TYPES-40`、`RESOURCES-41..44`）在 `8ed04491` 中尚未修改，仍全部稳定复现（`8 XFAIL / 0 XPASS`）**。
2. **针对 `8b88f2c9..8ed04491-dirty` 新增子系统的对抗审计（新增 13 个 `--tag round5` 用例，总规模 `679 -> 692`）**：
   - 全量实跑：`python3 tmp/adversarial/advtest.py run -j 2` -> **`675 PASS / 17 XFAIL / 0 FAIL / 0 XPASS / 0 ERROR`**（`lint` 0 问题，耗时 `48.7s`）。
   - **4 个新机制正向／沙箱守卫通过（`PASS`）**：`async effect` 传递 `Drop` 实参在 `LocalRuntime` 下精确单次析构（`resources/238`）、`ExtendedVariadicCollector` 单记录路由与泛型 `is_record`/`has_field`（`types/157`）、Proposal 0002 Tier-2 `HostInvocationPolicy` 默认拒绝／`HOME` 环境变量清理／`OutputTooLarge` 截断（`comptime/208`）、Tier-1 `invoke_fn` 全局可变 `static` 隔离（`comptime/209`）。
   - **新暴露 `8b88f2c9..8ed04491-dirty` 中的 7 项高危／高优缺陷（9 个 `XFAIL` 用例）**：
     - **`RESOURCES-45`（Critical，工作区 `library/builtin/numeric/bitvec.fl:868,947,1026,1105` 安全区伪造任意裸指针）**：新增的 `pub fn bitcast(self, comptime N: usize, comptime E: Type) -> Array<E, N>` 是无 `unsafe` 的安全公开方法，仅检查 `size_of` 相等即调用 `raw.transmute`；纯 Safe 代码写 `(0x1000u64'bitvec).bitcast(1usize, *u64)[0usize].*.*` 直接编过（`exit 0`，运行即 `SIGSEGV`）（`resources/235`）。
     - **`RESOURCES-46`（Critical，`8b88f2c9` `async effect` 局部栈指针跨异步任务逃逸 UAF）**：`async effect bg_read(p: *u64) -> u64` 返回的 `AsyncHandle<u64>` 完全丢失指针实参 `&p` 的可达性依赖，`var local_x = 0xDEADBEEFu64; return bg_read(local_x.ref)#;` 在函数栈帧销毁后把持有悬垂栈指针的异步任务句柄安全返回（`exit 0`）（`resources/236`）。
     - **`RESOURCES-47`（High，`8b88f2c9` `async effect` 返回 `Linear` 被 `AsyncHandle.drop` 静默销毁）**：`wrap_async_handle_ty`（`compiler/fcu_elab/src/exprs.rs:5405`）绕过 `AsyncHandle<T>` 的仿射 `where T`（`Once`）约束直接构造 `AsyncHandle<MustCommit>`，未 `.await` 时触发 `Drop` 静默丢弃 `Linear` 资源（`resources/237`）。
     - **`TYPES-41`（Medium，`8b88f2c9` `.await` 按方法名鸭子类型放行非 `builtin.Await` 类型）**：`elaborate_await_expr`（`exprs.rs:5570-5585`）优先按固有方法名 `"await_value"` 解析而未要求实现 `builtin.Await`（`types/154`）。
     - **`TYPES-42`（High，`0fa5237e` `Type.predicates.is_tuple` 把 `Array` 与 `Slice` 全部判为 `true`，且匿名记录 `Type.of` 谓词失效）**：`comptime_vm/src/vm.rs:5612`、`fcu_elab/src/exprs.rs:9143`、`fcu_iir/src/lower.rs:3305` 将所有 `TermData::NormalForm { .. }` 一律算作 `is_tuple == true`（未校验 `head == Tuple`），导致 `is_tuple(Array<u32, 4>)` 与 `is_tuple(Slice<u32>)` 均为 `true`（`types/155`）；同时 `Type.of({ x: 1u32, y: true })` 调用 `is_record`/`has_field` 返回 `false`（`types/156`）。
     - **`COMPTIME-31`（Critical，`252d444f` `meta.runtime.decode_flat` 完全未校验目标类型 `T`）**：`flat_value_to_term`（`compiler/comptime_vm/src/runtime_invoke.rs:199-346`）对基本类型、字符串、结构体和指针忽略 `expected_ty`：可将 `"NOT_A_U32"` 解码为 `u32`、将 `999999i64` 解码为越界 `u8`（`comptime/205`）、将单字段 `Tiny` 伪造为三字段 `VaultConfig` `ValNominal`、甚至将整数 `4096u64` 直接解码伪造为 `*u64` 裸指针（`comptime/206`）！
     - **`COMPTIME-32`（High，`252d444f` `meta.runtime.invoke_fn` 输入／`OutputType` 签名失配绕过）**：`invoke_fn(rt_returns_str, 5i32, u64)` 与 `invoke_fn(rt_add_one, "not_an_i32", i32)` 未校验函数入参／返回类型与 `In`/`Out` 一致性，直接返回类型错乱的值而不报错（`comptime/207`）。

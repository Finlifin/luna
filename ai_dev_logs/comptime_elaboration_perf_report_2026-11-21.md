# Comptime 与 Elaboration 性能分析报告（2026-11-21）

> 报告生成者：hydrogen（仅分析与测量记录；本轮先前的两项 `resolve` / `elaboration` 局部优化已保留并纳入前后对比）

## 1. 测量环境与工具限制说明

- **环境限制**：宿主机 `/proc/sys/kernel/perf_event_paranoid` 为 `2`，非特权用户调用 `perf record`（包括 `cpu/cycles/Pu` 与 `cpu-clock:u`）会触发内核权限拒绝（`Failure to open event ... perf_event_paranoid setting is 2`）。
- **替代采集方案**：使用 `valgrind --tool=callgrind` 对 **release** 二进制进行精确指令级（`Ir`）调用图采样，并通过 `callgrind_annotate --tree=calling` 生成交互式 SVG 火焰图，结合 `development/comptime_bench.py` 与 `development/builder_source_bench.py` 获取墙钟耗时与堆分配统计。

### 生成的火焰图产物
- `luna check`（`host-math-tests.fl --sysroot library`）：[flamegraph_luna_check_2026-11-21.svg](flamegraph_luna_check_2026-11-21.svg)（总 `Ir`: `11,647,695,704`）
- `luna comptime`（`sysroot-meta-math.fl --sysroot library --entry run`）：[flamegraph_luna_comptime_2026-11-21.svg](flamegraph_luna_comptime_2026-11-21.svg)（总 `Ir`: `11,798,161,918`）
- `comptime_interpretor` 隔离 VM 基准（`invocation`）：[flamegraph_comptime_vm_invocation_2026-11-21.svg](flamegraph_comptime_vm_invocation_2026-11-21.svg)（总 `Ir`: `1,816,139,895`）

---

## 2. 端到端基准与前后对比（Release）

| 负载 | 优化前墙钟 | 优化后墙钟 | 提升 | 优化前 `Ir` | 优化后 `Ir` |
| --- | --- | --- | --- | --- | --- |
| `luna check development/examples/host-math-tests.fl --sysroot library --build-target x86_64 linux 64` | 2.097s | **0.656s** | **3.20x** | 54.62B | **11.65B**（4.69x） |
| `luna comptime development/examples/sysroot-meta-math.fl --sysroot library --build-target x86_64 linux 64 --entry run` | 2.056s | **0.667s** | **3.08x** | — | **11.80B** |
| `builder_source_bench.py`（`count=16`） | 2.087s | **1.044s** | **2.00x** | — | — |
| `builder_source_bench.py`（`count=256`） | 2.087s | **1.064s** | **1.96x** | — | — |
| `builder_source_bench.py`（`count=4096`） | 2.529s | **1.506s** | **1.68x** | — | — |

已消除的前两项瓶颈：
1. `elaboration::program::Checker::observe_input_domain` 原先对全包 `trait_parameter_types`、`normal_input_prefixes`、`normal_parameters` 做 `O(N)` 线性扫描（原占 `luna check` **61.42%** / 33.55B `Ir`）；增加 `parameter_domain_owners: HashMap<DeclarationId, OwnerId>` 后降至 **0.87%**（0.10B `Ir`）。
2. `resolve::module_builder::ModuleBuilder::rebuild_globs` 原先在每条未解析显式导入时无条件重建，且在循环内用 `pending_explicit` 线性扫描 `unresolved_imports`（原占 9.89B `Ir`）；加入 `globs_dirty` 与 `HashSet<(ScopeId, Symbol)>` 预索引后降至 **5.04%**（0.59B `Ir`）。

---

## 3. Elaboration 与前端剩余热点（`11.65B Ir`）

### 3.1 `callgrind` Top Self-Time（`luna check`）

| 占比 | 指令数 (`Ir`) | 函数 | 归属 |
| --- | --- | --- | --- |
| 8.23% | 958,968,647 | `<elaboration::program::Checker>::nominal_context` | `elaboration` |
| 7.67% | 893,901,917 | `Sip13Rounds::write`（HashMap 默认 SipHash） | `std` / `resolve` / `elaboration` |
| 5.46% | 635,491,410 | `RandomState::hash_one::<&Symbol>` | `resolve` |
| 5.26% | 612,780,886 | `<elaboration::program::Checker>::binder_assumptions` | `elaboration` |
| 5.15% | 599,993,707 | `free` | `libc` |
| 5.04% | 586,675,724 | `<resolve::module_builder::ModuleBuilder>::rebuild_globs` | `resolve` |
| 3.41% + 3.13% | 762,379,842 | `malloc` / 内部分配路径 | `libc` |
| 2.78% | 323,375,831 | `<nir::program::Package>::declaration_parameter_domains_checked` | `nir` |
| 2.13% | 248,549,652 | `<hir::Package>::owner_definition` | `hir` |
| 1.25% | 145,166,037 | `<ptc::Context>::admit_nominal_constructor` | `ptc` |

### 3.2 `callgrind` Top Inclusive-Time（`luna check` / `luna comptime`）

- `elaboration::program::elaborate_packages_for_target`：**64.36%**（7.50B `Ir`）
  - `<program_verification::flow::Walker>::child` / `inner`：**43.17%**（5.03B `Ir`；在 `luna comptime` 中占 **49.22%** / 5.81B `Ir`）
  - `<elaboration::program::Checker>::check_source_function`：**30.24%**（3.52B `Ir`）
- `resolve::module_builder::build_package_set_with_preludes`：**28.39%**（3.31B `Ir`）

### 3.3 核心原因与建议

1. **`Checker::nominal_context()` 重复全量重建（~1.10B `Ir`，占 ~9.5%）**
   - 位置：`compiler/elaboration/src/program.rs:4841-4893`
   - 原因：每次构建上下文都会遍历全包 `self.package.owners()` 和 `self.normal_parameters`，从零创建 `ptc::Context` 并逐一调用 `admit_nominal_constructor` / `admit_congruence`。
   - 建议：在 `Checker` 上缓存基础 `nominal_context`，仅在 `code_packet_nominals`、`structs` 或 `normal_parameters` 新增项时增量更新并 `.clone()`。

2. **`prepare_required_root_with_live_inputs()` 每次 required comptime 调用都克隆整包并冷建会话**
   - 位置：`compiler/elaboration/src/program/required.rs:1483-1523`
   - 原因：每次执行 elaboration 内的 comptime 求值，都重新克隆 `structs`、`newtypes`、`alias_contracts`、`enums`、`refinements`、`definition_attributes`、`runtime_domains`，重建 `function_parameter_metadata()` 与 `normal_form_metadata()`，并调用 `RequiredWorld::capture` 冷建求解环境。
   - 建议：对不变的 sysroot / 已完成声明部分使用持久化或 `Arc` 共享只读视图，并复用 `CodeSession` 编译缓存，避免每次 required 求值付出冷启动成本（参见下方 `source_session` 差距）。

3. **`program_verification::flow::Walker` 在 `elaborate_candidate` 中占总耗时 43%–49%**
   - 建议：排查 `flow::Walker` 是否对未修改的 sysroot 签名/函数体重复执行全量流分析，或存在不必要的状态克隆与边界检查。

4. **高频 `HashMap<Symbol, ...>` 使用默认 `RandomState`（SipHash 1-3）**
   - `Sip13Rounds::write` + `hash_one::<&Symbol>` 合计占 **13.13%**（1.53B `Ir`）；`Symbol` 本身为整数句柄，改用 `FxHashMap` / 无加密哈希可显著降低解析与查找开销。

---

## 4. Comptime VM 性能瓶颈（`comptime_interpretor`）

### 4.1 `comptime_bench.py` 实测数据（Release）

| 基准 | 关键场景 | 耗时 / 调用 | 堆分配 / 调用 | 分配字节 / 调用 | VM 步数 |
| --- | --- | --- | --- | --- | --- |
| `invocation` | `reads=0, locals=0` | 552–562 ns | 6.00 | — | 9 |
| `invocation` | `reads=0, locals=64` | 8,625–8,805 ns | **144.00** | — | 398 |
| `invocation` | `reads=256, locals=64` | 18,970–19,100 ns | **161.00** | — | 973 |
| `list_append` | `count=16, general=false` | 46,587 ns | 1,153 | 143 KB | 2,109 |
| `list_append` | `count=256, general=false` | 646,993 ns | 16,997 | 1.98 MB | 31,869 |
| `list_append` | `count=1024, general=false` | **2.58 ms** | **67,687** | **7.87 MB** | 127,101 |
| `list_append` | `count=1024, general=true` | **5.09 ms** | **134,727** | **13.45 MB** | 231,011 |
| `type_list_index` | `length=4096, reads=1, literal` | **340 µs** | 69 | **1.25 MB** | 53,326 |
| `type_list_index` | `length=4096, reads=64, general` | **4.97 ms** | 1,021 | **1.37 MB** | 842,293 |
| `source_session` | `world=32, cold-prepare` | **73.7 µs** | **2,300** | — | 3,107 |
| `source_session` | `world=32, warm-prepare` | **376 ns** | **0** | — | 1 |

### 4.2 `callgrind` 调用图分解（`invocation` 基准，`1.82B Ir`）

在 `comptime_interpretor::Interpreter::invoke`（占总 `Ir` **98.40%**）内部，耗时几乎对半拆分为：

1. **调用准备与参数准入 `begin_invocation`：48.36%**
   - `bind_invocation_inputs` 占 **41.80%**（`compiler/comptime_interpretor/src/lib.rs:2008-2089`）：
     - `check_comptime_domain` 占 **19.23%**，其中 `validate_comptime_storage_with_nominals` / `validate_resolved`（`18.31%`）在每次调用的每个参数上都新建 `HashMap<Term, ()>`（使用 `SipHasher`）。
     - `selected_type_view`（1.73%）+ `selected_types::normalize`（1.46%）对每个参数重复构造／规范化类型视图。
     - `Environment::insert`（3.46%）与 `Environment` 内部 `Vec` / `BTreeMap` 作用域分配导致 `locals=64` 时单次调用即产生 144 次堆分配。

2. **帧执行与表示克隆 `run_activation`：50.00%**
   - `Interpreter::run_frame`：inclusive **31.86%**，self **11.23%**。
   - `clone_representation`（self **7.66%**）+ `Value::clone`（self **4.04%**）+ `drop_glue::<Value>`（self **3.18%**）：热路径上存在大量 `Value` 与表示对象的深拷贝及释放。

### 4.3 Comptime VM 关键问题与建议

1. **单态／已校验函数的重复参数准入（占 `invoke` 41.8%）**：对于 `comptime_only` 且不依赖后序参数的普通单态函数，可在函数编译／准备阶段预校验并缓存参数域（避免每次调用重建 `HashMap<Term, ()>` 与重复跑 `validate_comptime_storage_with_nominals`）。
2. **`list_append` 每次追加约 66 次分配**：每次 `ListConcat` / `Assign` 都触发表示校验、checkpoint 与整段拷贝；对唯一所有权（`owned` 或引用计数为 1）的 `Value::List` 应支持原地 amortized `push`（并保持 O(1) 摊还域校验），避免 `O(N^2)` 拷贝与分配。
3. **`type_list_index` 入口全量列表校验**：读取 4096 长度列表的 1 个元素耗时 340 µs、分配 1.25 MB，因为入口处对整条列表做了全量元素表示校验与 checkpoint；已准入的 `Value::List` 应保留已校验标记或增量校验，索引读取不应按列表长度 `O(N)` 扫描／拷贝。
4. **`Environment` 与 `Activation` 池化／栈复用**：`Environment` 寄存器槽与 `Activation` 帧可在调用栈上复用或使用固定槽数组（`SmallVec` / 预分配调用栈），消除每帧数十到上百次小对象 `malloc`/`free`。

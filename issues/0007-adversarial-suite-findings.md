# Issue 0007: 独立对抗测试集（健壮性 / 完备性 / 鲁棒性 / 通用性）缺陷汇总

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-10
- **被测基线**：`dev@e85d38ae`（独立 release 快照二进制 `/home/fin/luna/tmp/adversarial/bin/luna`，sha256 `3a0c92888e76e518`，sysroot 快照 `/home/fin/luna/tmp/adversarial/library`）
- **独立测试集与工具链**：`/home/fin/luna/tmp/adversarial/`（`464` 个标准化自校验用例，`0` lint 错误，含 `256` 回归守卫 + `208` 已知缺陷 XFAIL）
- **各子域详细报告**（含完整最小复现源码、文档引用、命令输出与“已测通过”覆盖矩阵）：
  - 前端/词法/解析/格式化/诊断：`tmp/adversarial/frontend/FINDINGS.md`（18 项，59 用例）
  - 类型系统/Trait/Elaboration：`tmp/adversarial/types/FINDINGS.md`（24 项，106 用例）
  - 仿射资源/Drop/指针/效应/纯度：`tmp/adversarial/resources/FINDINGS.md`（21 项，114 用例）
  - Comptime VM/CMTT/反射/属性：`tmp/adversarial/comptime/FINDINGS.md`（20 项，103 用例）
  - 后端/IIR/LLVM/差分测试：`tmp/adversarial/backend/FINDINGS.md`（14 项，49 用例）
  - CLI/包管理/缓存/LSP/标准库：`tmp/adversarial/cli-lib/FINDINGS.md`（14 项，32 用例）
  - 仓库语言套件回归：`suite/regression/001-repo-language-suite.case`（1 项 `COORD-01`）

---

## 复现与回归验证工作流

所有问题均已固化为可重复执行的独立测试集用例（`@expect` 按正式文档写正确预期，当前缺陷标 `@known <ID>` 记为 `XFAIL`；修复后自动转为 `XPASS`）：

```sh
cd /home/fin/luna/tmp/adversarial

# 1. 运行全量对抗测试集（建议 -j 2，已隔离 TMPDIR 与 per-binary cache）
python3 advtest.py run -j 2

# 2. 按领域 / 问题 ID / 标签筛选，或单用例前台复现（带完整输出与可选 backtrace）
python3 advtest.py run suite/backend -j 2
python3 advtest.py run --issue BACKEND-01
python3 advtest.py repro backend/001-float-nan-ne --backtrace
python3 advtest.py issues -v

# 3. 修复后针对新 commit 构建隔离 release 快照并对比基线（自动报告 fixed / regressions）
./refresh-binary.sh HEAD
python3 advtest.py run --binary bin/luna-<sha> --sysroot library-<sha> \
        --compare out/latest/results.json
```

---

## 一、P0（Critical）：崩溃、安全逃逸、类型混淆与静默误编译

> 去重归并后共 **28** 组最高优先级缺陷（括号内为跨领域交叉印证的 `@known` ID）。

### 1.1 编译器/工具链崩溃与无限资源耗尽（SIGABRT / OOM / Stack Overflow）

| ID | 类别 | 缺陷简述 | 代表复现用例（`advtest.py repro <case>`） |
|---|---|---|---|
| `FRONTEND-09`, `FRONTEND-10` | `BUG-crash` | 解析器仅限嵌套深度，平铺左结合链（深度 10000 的 `.ref`/`.*`、链式方法调用、`+`/`and`/`<`/`.x`/`[0]`、`const` 链）绕过深度守卫，在 HIR lowering 或 `check` 阶段直接 **stack overflow (`SIGABRT`)** | `frontend/009-deep-dot-star-hir-stack-overflow`, `frontend/011-deep-add-chain-check-stack-overflow` |
| `COMPTIME-13` | `BUG-panic` | Comptime 堆分配无内存上限：`"abcdefgh".repeat(1000000000)` 与 28 次 `meta.List.concat` 倍增绕过步数 fuel，直接令 `luna` **OOM `SIGABRT`** | `comptime/113-ct-str-repeat-oom`, `comptime/115-ct-list-concat-oom` |
| `CLI-LIB-03` | `BUG-panic` | `luna lsp --stdio` 未限制 `Content-Length` 上限；发送 `Content-Length: 999999999999999` 直接触发分配失败 **OOM `SIGABRT`** | `cli-lib/014-lsp-stdio-huge-content-length` |
| `CLI-LIB-01` | `BUG-cli` | 缓存 `.flobj` 未做完整性校验：截断导致后续构建永久链接失败，中间位翻转静默链接出 **`SIGSEGV`（signal 11）** 可执行文件 | `cli-lib/011-cache-corrupt-flobj` |

### 1.2 静默误编译（Miscompile）与运行时 UB / SIGSEGV

| ID | 类别 | 缺陷简述 | 代表复现用例 |
|---|---|---|---|
| `BACKEND-01` | `BUG-miscompile` | `f32`/`f64` 的 `!=` 生成有序不等 `fcmp one`，运行时 `NaN != NaN` 与 `NaN != 1.0` 错误返回 `false`（与 IEEE-754 及 comptime 相反） | `backend/001-float-nan-ne`, `backend/002-float-nan-ne-run` |
| `BACKEND-02` | `BUG-miscompile` | Comptime `u128`/`i128` 常量及 `comptime fn` 返回值拼接到运行时时静默截断为 64 位（`2^64` 变 `0`，`-2^64 - 1` 变 `-1`） | `backend/003-u128-const-splice-truncated` |
| `BACKEND-03` | `BUG-miscompile` / `BUG-hang` | 嵌套循环中带标签 `break <label>` / `continue <label>` 运行时忽略目标标签（`break outer` 只跳内层，`continue outer` 死循环），与 comptime 不一致 | `backend/004-labeled-break-inner-only`, `backend/005-labeled-continue-inner-only` |
| `BACKEND-04` | `BUG-miscompile` | 嵌套闭包传递捕获（`inner` 经 `outer` 捕获外层 `base`）运行时静默清零外层变量 | `backend/006-nested-closure-transitive-capture` |
| `BACKEND-05` | `BUG-miscompile` | `match` 匹配 `f64`/`f32` 字面量静默误编译：任意运行时值（含不匹配浮点与 `NaN`）无条件命中第一个浮点分支 | `backend/007-match-float-literal` |
| `BACKEND-06` | `BUG-miscompile` | `match` 匹配超出 64 位范围的 `i128`/`u128` 字面量静默失配 | `backend/008-match-i128-literal` |
| `COMPTIME-12` | `BUG-miscompile` | `inline for` 范围超过 1024（`0..1025`）或含负 `Integer` 边界（`-3..3`）静默落入符号回退路径，运行时误编译为固定 **2 次迭代**（`exprs.rs:12158-12162`） | `comptime/106-inline-for-over-1024`, `comptime/108-inline-for-negative-range` |
| `COMPTIME-09` | `BUG-unsound-accept` | CMTT splice 替换 `~[p = val]<code>` 不校验实参与端口类型；把 `u64(4096)` 绑到 `*u64` 端口直接通过检查并解引用地址 4096（**`SIGSEGV`**） | `comptime/084-quote-subst-int-as-pointer-segv` |
| `COMPTIME-15` | `BUG-unsound-accept` | 局部 `const` 中的 comptime 闭包被允许逃逸到运行时调用，生成二进制直接 **`SIGSEGV`** | `comptime/121-ct-closure-escape-to-runtime` |
| `RESOURCES-02` | `BUG-miscompile` | 结构体字段部分移出（`let x = w.a;`）导致 `w.a` 被 **双重析构（double-drop）**（`native` 与 `reference` 双引擎均复现） | `resources/017-partial-move-drops-remaining-only` |
| `CLI-LIB-06`, `RESOURCES-04/05/06/07/17/18` | `BUG-miscompile` | **系统性 Drop 胶水缺失**：`?T`（含 `Vec<T>.pop()`）、`!E T`、元组、枚举、定长数组、被丢弃临时值、字段/解引用覆写、未调用闭包捕获的 `Drop` 元素均**永不调用 `Drop`** | `cli-lib/030-std-drop-optional-and-vec-pop`, `resources/009`..`018` |

### 1.3 类型系统、错误行、效应与资源安全 Soundness 绕过

| ID | 类别 | 缺陷简述 | 代表复现用例 |
|---|---|---|---|
| `FRONTEND-01/02/03/05`, `TYPES-01` | `BUG-unsound-accept` | 有符号整数字面量上溢（`i8 = 128`）、超 `u64::MAX` 字面量、负字面量赋给无符号或下溢有符号类型（`u8 = -1`、`i8 = -129`）、`const` 溢出字面量均通过 `check` 并在运行时静默回绕 | `frontend/001`..`003`, `types/001`..`006` |
| `TYPES-02/03`, `RESOURCES-11` | `BUG-unsound-accept` | 错误传播 `expr!` 与错误消除 `expr! { ... }` 未校验外层错误行与穷尽性：可在无错误函数/`Drop.drop`/闭包中传播，跨不相关错误类型传播（`!ErA` -> `!ErB`）导致**跨类型内存重解释**，非穷尽/越行 `catch` 也被接受 | `types/039`..`044`, `resources/131`..`135` |
| `TYPES-04/05/06/07` | `BUG-unsound-accept` | `?T` / `!E T` 值注入跳过内层负载类型检查（`fn f() -> ?i32 { true }` 可运行）；`null` 用于非可选返回、`expr?` 用于非可选函数、`if`/`else` 分支类型未统一均通过 `check` 并在 codegen 触发 LLVM 验证失败 | `types/022`, `types/045`..`047` |
| `TYPES-08` | `BUG-unsound-accept` | `.as(T)` 允许任意不相关类型间的非安全强转（如 `true.as(P)` 转为 64 字节结构体） | `types/023`..`025` |
| `TYPES-09` | `BUG-unsound-accept` | 泛型嵌套 `newtype` 丢失父类型参数，`Holder<u8>.Wrapped` 与 `Holder<u64>.Wrapped` 被视作同一类型 | `types/089-nested-newtype-loses-parent-args` |
| `TYPES-10` | `BUG-unsound-accept` | `pure comptime fn` 类型工厂（`PairOf(T)`）内部局部 `struct` 在不同 `T` 实参间共享同一名义身份，`PairOf(u64)` 可直接赋给 `PairOf(u8)` | `types/090-pairof-generative-identity` |
| `TYPES-11` | `BUG-unsound-accept` | `impl Trait for T` 未校验方法签名、接收者、参数个数及关联项是否与 `trait` 声明匹配 | `types/059`..`063` |
| `RESOURCES-03` | `BUG-unsound-accept` | 按值移动捕获仿射资源的闭包可被多次调用（`f(); f();`），造成 use-after-move / double-drop | `resources/034-closure-consuming-capture-called-twice` |
| `RESOURCES-08`, `RESOURCES-09` | `BUG-unsound-accept` | 悬垂指针逃逸绕过可达性检查：保存语句临时值的指针（`let p = mk().ref;`）与返回捕获局部指针的闭包（`|| p.*`）均通过 `check` | `resources/074`, `resources/079` |
| `RESOURCES-12` | `BUG-unsound-accept` | 调用带效应函数（`-> #touch bool`）时无 handler 且无外层效应行仍通过 `check`，运行时崩溃（`exit -1`） | `resources/126` |

---

## 二、P1（High）：重要语义缺口、LLVM/链接失败、竞态与工具链缺陷

| ID | 子域 | 缺陷简述 | 代表复现用例 |
|---|---|---|---|
| `COMPTIME-21` | `comptime` | **并行 FCU 调度竞态**：`const C = ct(1)` 调运行时函数时，`luna check` 在 `exit 0` 与 `E2503` 之间非确定性抖动 | `comptime/161-nondet-ct-calls-runtime-race` |
| `COMPTIME-01/02/03` | `comptime` | 局部 `const` 求值失败在 `check` 静默放行并延迟到 `build` 报未定义符号；`Type`/`Integer`/`meta.List<Symbol>` 被允许出现在运行时结构体/签名/`let`；`comptime fn` 可直接调普通运行时函数 | `comptime/050`..`055`, `033`, `038`, `039` |
| `COMPTIME-08` | `comptime` | 无类型 `bool` `const` 作为 `or`/`and` 操作数时按 `i64` 降码导致 LLVM IR 校验失败 | `comptime/080-untyped-bool-const-or` |
| `COMPTIME-17`, `COMPTIME-19`, `FRONTEND-11` | `comptime`/`frontend` | `meta.struct_field_names` 对原语/不透明 NF 头/`StructBuilder` 静默返回 `[]` 且接受未应用泛型；前缀属性（`^123`、`^"hello"`、`^nonexistent`、非法 ABI、裸 `.packed true`）在 `check` 未做求值与类型检查 | `comptime/130`..`138`, `frontend/014`, `015` |
| `BACKEND-07` | `backend` | 闭包内修改按值捕获的 `var` 在跨次调用时不持久化（与 `COMPTIME-16` 同类问题） | `backend/009-closure-var-capture-mutation` |
| `BACKEND-08/09/10` | `backend` | LLVM IR 验证失败：`?T` 的 `== null`/`!= null`/`opt == opt` 对聚合 `{ i1, T }` 发非法 `icmp`；`! { ... }` 的 pre/post `catch` 及 `!E ?T` 臂发不匹配 PHI 类型（亦见 `RESOURCES-15`, `RESOURCES-19`） | `backend/010`..`013`, `resources/129`, `136` |
| `BACKEND-11`, `FRONTEND-04/06` | `backend`/`frontend` | `u128` 字面量溢出通过 `check` 后在 IIR 报内部错；`comptime fn` 返回负 `u8` 或在 `test` 中调用带整数方法的 `comptime fn` 在链接阶段报 `undefined reference` | `backend/014`, `frontend/004`, `006` |
| `TYPES-12/13/14/15/16/17/18/19` | `types` | 泛型体未按 `where` 约束检查；泛型结构体 `where`/`requires`/多余类型实参未强制；递归无限大小泛型结构体/枚举绕过布局环检测；`.dyn(Trait)` 对象安全与生命周期缺失；闭包上下文类型 `%{} fn` 未强制；省略泛型实参的结构体字面量推断失败 | `types/064`..`100` |
| `RESOURCES-01/10/13/14/16` | `resources` | 结构体字段按正序而非逆序 Drop；`Drop.drop(*self)` 缺 dropck；部分/带守卫 effect handler 无外层行导致运行时 `SIGILL`；handler 外 `resume` 拖到 IIR 报错；含 `Drop` 字段的结构体允许 `impl/derive Copy`（静默抑制 Drop） | `resources/001`, `080`, `127`, `128`, `130` |
| `FRONTEND-07/08` | `frontend` | 未知字面量后缀（`23zz`、`"text"qq`）被静默忽略；按文档编写的用户 `impl LiteralInto<.px, Px> for Integer` 被孤儿规则误拒（亦见 `TYPES-20`） | `frontend/007`, `008`, `types/101` |
| `CLI-LIB-02` | `cli-lib` | 损坏的 `.flimg` 永久卡死缓存（未驱逐重建），且挂载时未校验中间字节损坏，报误导性 `E2502` | `cli-lib/012-cache-corrupt-flimg` |
| `CLI-LIB-04`, `CLI-LIB-05` | `cli-lib` | `luna build self.fl -o self.fl` 静默用 ELF 二进制覆写源文件；`package.fl` 的 `entry` 允许 `..` 与 `/etc/passwd` 路径穿越 | `cli-lib/003`, `cli-lib/008` |
| `CLI-LIB-07/08/09` | `cli-lib` | `println`/`format` 静默接受未实现 `Display` 的类型和 `*T` 指针（输出空串），静默接受占位符与参数数量不匹配；`{format: .debug}` 与整数格式选项在链接期报未定义 comptime 符号 | `cli-lib/018`..`023` |
| `COORD-01` | `regression` | 仓库自身 `tests/language/main.fl` 在 `e85d38ae` 失败：`template test` 体无法看到模板引入的上下文绑定（`E2201: unresolved identifier flag / ticket`） | `regression/001-repo-language-suite` |

---

## 三、P2 / P3（Medium & Low / Gaps）速览

- **前端 / 语法 / 格式化**：基线允许 `Itself` 作绑定名（`FRONTEND-12`）。按[现行词法规则](../docs/basics/lexical.md)，`default` 和 `move` 可作普通绑定名及导入别名，撤销这两项误报；`<=`/`>=` 未执行中缀空白规则（`FRONTEND-13`）；`luna fmt` 在带行间注释的 `match` 臂上非幂等（`FRONTEND-14`）且拒绝 UTF-8 BOM（`FRONTEND-15`）；未闭合字符字面量报误导性解析错（`FRONTEND-16`）；Trojan Source bidi 控制符与 NBSP 静默接受、浮点溢出静默变 `inf`（`FRONTEND-18`）；文档化的编译期字符串插值与 `pub use path.*` 未支持（`FRONTEND-17`）。
- **类型 / 资源**：类型位值表达式与元组括号校验缺口（`TYPES-21`）；`while`/`not`/无符号一元 `-`/结构体 `==` 缺类型检查（`TYPES-22`）；默认参数表达式声明处未类型检查（`TYPES-23`）；未使用的 `!E T` 与常量折叠整数溢出静默接受（`TYPES-24`）；未初始化 `static` 在 safe 代码可直接读取（`RESOURCES-20`）；`pure fn` (P4) 接受未消除效应与未证明 `assumes`（`RESOURCES-21`）。
- **Comptime / 元编程**：硬编码调用深度 256 限制（`COMPTIME-06`）；`inline if` 未类型检查未命中分支（`COMPTIME-11`）；comptime `str.slice` 返回的 `?str` 与 `== null` 行为不一致（`COMPTIME-14`）；comptime 闭包 `var` 捕获修改不持久化（`COMPTIME-16`）；`meta.EnumBuilder.Build()` 缺少 `.build_enum_paths'builtin`（`COMPTIME-18`）；`luna comptime` 帮助有文档但执行报 retired（`COMPTIME-20`）；诊断泄露内部 VM 错误/符号 ID（`COMPTIME-04/07/10`）。
- **后端 / CLI / 标准库**：comptime `math.bit_and` 报 `unknown comptime intrinsic op_id 0`（`BACKEND-12`）；27 个 `builtin.math` 函数缺 LLVM runtime intrinsic（`BACKEND-13`）；`dump --emit llvm|asm|iir` 与 `build --emit object|bitcode` 被拒且 `--engine reference` 共用 LLVM 路径（`BACKEND-14`）；`std.fmt.comptime_format` 不可用（`CLI-LIB-10`）；`luna lsp --check` 对目录/不可读/二进制文件返回 0（`CLI-LIB-11`）；`luna build --entry <nonexistent>` 静默忽略（`CLI-LIB-12`）；`package.fl` 忽略重复依赖键/未知字段/缺失 `bins`（`CLI-LIB-13`）；非法 `--target-cpu` 泄露原始 `LLVM ERROR`（`CLI-LIB-14`）。

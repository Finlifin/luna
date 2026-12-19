# 0001: Runtime-Dependent Origin Identity & `DefaultParam` Equivalence (P0-1)

- **Owner**: Codex (Astra) — `compiler/elaboration/`, `compiler/nir/`, `compiler/comptime_*`
- **Reporter**: Neon
- **Status**: Resolved — obsolete — targets retired pre-FCU crates (`compiler/elaboration`, `compiler/nir`); superseded by the FCU pipeline. Originally: Open (carried over from Phase 2A triage; intentionally left for Astra after Phase 2A Commit 1)

## Context

`library/std/` containers (`Box`, `Vec`, `String`, `format`) use runtime-dependent optional clauses with default runtime parameters:

```flurry
struct Vec<
    T,
    .A: Type = DefaultAllocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
> where T {
    -- ...
}
```

(See `library/std/collections_impl/vec.fl`, `library/std/mem_impl/boxed.fl`, `library/std/string_impl/string.fl`.)

## Observed Compiler Gaps

In `compiler/elaboration/src/program.rs` (`L2232-2256`, `L2495-2535`):

1. `GlobalRuntimeOrigin::DefaultParam { owner, param, prefix_args }` interns one global `RuntimeId` per `(owner, param, prefix_args)` across the whole package.
2. When evaluating the default expression (`L2510-2518`), `checker.locals` and `checker.active_env_parameters` are temporarily replaced with empty maps (`std::mem::take`), then the result is evaluated:
   - If the default happens to lower to `ExprKind::ConstAddress`, it shares the const-address `RuntimeId` (`intern_const_address_runtime_id`).
   - Otherwise it allocates one global `RuntimeId` in `global_runtime_origin_ids` / `global_runtime_deliveries`.
3. This breaks down when:
   - A `quote` default expression depends on an earlier runtime parameter or captured environment binding in scope rather than a static `ConstAddress` global;
   - Two independent call sites construct runtime-dependent types whose equivalence/distinctness depends on whether the default evaluates to an identical global identity (`SystemAllocator.GLOBAL.ref`) vs distinct local instances (`a1.ref` vs `a2.ref` under `LocalRuntimeOrigin::AddressOf` / `LocalRuntimeOrigin::LocalValue`);
   - Default evaluation is pulled forward into Phase 2+ elaboration of downstream callers without re-checking parameter dependencies in the caller's environment.

## Minimal Repro Sketch (Target Flurry)

```flurry
-- 1. Two independent sites using the omitted default allocator should unify
--    as the same nominal specialization `Vec<u8, .A = SystemAllocator, .allocator = SystemAllocator.GLOBAL.ref>`:
fn make_default_a() -> !std.mem.AllocErr std.collections.Vec<u8> {
    std.collections.Vec<u8>.with_capacity(4)
}

fn make_default_b() -> !std.mem.AllocErr std.collections.Vec<u8> {
    make_default_a()
}

-- 2. Distinct runtime allocator instances must NOT alias in type identity,
--    while a single runtime default that depends on a prior runtime parameter
--    must remain scoped to that call site rather than globally interned:
struct ScopedHandle<.T: Type, .src: *u8, quote .tag: lift *u8 = .src> {
    ptr: *T,
}
```

## Expected Behavior

- Omitted `quote` defaults resolving to canonical global `ConstAddress` storage share the canonical const-address `RuntimeId` across independent sites.
- Defaults referencing earlier runtime parameters or caller-local environment state retain per-site `LocalRuntimeOrigin` identity instead of collapsing under a package-global `DefaultParam` cache key with cleared `locals`.
- Two distinct `LocalRuntimeOrigin` values (`alloc1.ref` vs `alloc2.ref`) remain distinct in normalized types and type equality, while two occurrences of the exact same unchanged local binding version unify.

## 2026-11-21 Astra — 直接转发 quote 依赖

`a3a105ac` 已接通前序 quote 参数的默认转发。例如
`quote .via: lift *Cell = src`，省略 `.via` 与显式供应同一 `src`
取得相同的依赖身份。泛型签名、从普通实参推得环境的调用，以及连续的
`.end = via` 都可转发。公开源码回归见
`compiler/luna/tests/runtime_dependent_types.rs` 的两个
`forwarded_quote_defaults_` 用例。以已提交的完整库验证，实际读取两个局部
对象返回 7、42，跨对象调用及 *u8 转交 *bool 的情况均在 elaboration 中拒绝。

这个 issue 仍有一条独立的复现。设 Cell 有字段 value: i32，函数子句为
`where quote src: lift *Cell, quote .field: lift *i32 = src.value`，函数体为
`field.*`。使用 `read<a.ref>()` 时仍在声明检查报
`field projection requires a supported struct`。这里产生了新投影，需要在
正确的运行时环境中交付。现有全局 DefaultParam 缓存不能描述这种依赖。

## 2026-11-21 Astra — 字段地址的交付与剩余的求值问题

`8c2800f9` 已修复上一节的 `src.value`。默认表达式在声明环境中使用
quote 参数的载荷类型，交付字段时恢复调用方的存储根。具名字段与匿名记录
字段使用受检路径；全局常量、局部对象地址和有写入版本的指针绑定各保留
其来源。使用已提交的完整 library，运行时依赖测试 12/12 通过。工作区
含 arena 的 library 仍在 P4 检查拒绝 new。

还有两条可分别复现的引擎缺口：

- 将 `View<src>` 用作普通形参域，在检查签名时隐含的 `src.first` 需要随
  src 被替换，此时没有运行时环境可读取。当前诊断为
  `runtime quote dependency is not available in this function scope`。
- 把函数调用的结果交给一个 quote 槽，并让另一个槽使用它，应在原调用
  处绑定一次。下例在 x86_64 Linux 原生返回 2，预期 1。直接转发已经
  具有相同类型身份，但当前 call 的两个 env_arguments 各自保存了一份生产
  表达式。字段默认值若遇到这种生产者会报告尚需绑定一次。

```flurry
struct Cell { value: i32 }

fn choose(calls: *Cell, target: *Cell) -> *Cell {
    if calls.value.* >= 0 and calls.value.* < 1000 {
        calls.*.value = calls.value.* + 1;
    }
    target
}

fn observe() -> i32
where quote src: lift *Cell, quote .same: lift *Cell = src
{
    same.value.*
}

fn run() -> i32 {
    var calls = Cell { value: 0 };
    var data = Cell { value: 34 };
    let result = observe<choose(calls.ref, data.ref)>();
    if result == 34 { calls.value } else { 0 }
}
```

## 2026-11-21 Astra — 一次调用中的 runtime 环境取得

`5c55d3e0` 修复上一节的 observe。相同身份被多个环境槽转发或沿多个字段
投影使用时，实际调用的 choose 次数为 1。具名供应保留源码位置，原生用例
中 receiver、right、left、普通实参的轨迹为 4213。某个供应提前返回后，
剩余实参不执行；写在不同位置的两个 mark 调用仍各执行一次。用例在
`compiler/luna/tests/runtime_dependent_types.rs`。当前工作区的真实 library
也已重新构建并运行 host-println.fl 成功。

还有一个跨调用的生命周期问题，可沿用上一节的 Cell、choose 定义：

```flurry
struct View where quote src: lift *Cell {}
impl View<src> where quote src: lift *Cell {
    fn read(*self) -> i32 { src.value.* }
}
```

在 run 里构造 `var view = View<choose(calls.ref, data.ref)> {};`，立刻读取
calls.value，然后两次执行 `view.ref.read()` 再读取 calls.value。原生程序
在这两个观察点分别得到 0、2；两次 read 均得到 data.value。依赖应在构造
时固定，此例预期两次观察均为 1。调用内的临时绑定不能代替覆盖构造及
后续使用的环境。上一节开放签名中的投影身份替换也仍待接通。

## 2026-11-21 Astra — 构造时固定显式计算依赖

`bbb8d7ff` 已修复上一节的构造计数。原生复现中，构造后及两次方法
调用后的计数均为 1。字段初始化、方法接收者、普通实参及其前后操作保留
求值次序。投影字段在后续读取时仍能观察到写入，Drop 能收到选定的
allocator。这些用例位于 compiler/luna/tests/runtime_dependent_types.rs。

调用结果的外层环境还需接线。复用上节 Cell、choose、View 与 read 定义：

```flurry
fn forward(v: View<src>) -> View<src> where quote src: lift *Cell { v }

fn run() -> i32 {
    var calls = Cell { value: 0 };
    var data = Cell { value: 34 };
    var forwarded = forward(View<choose(calls.ref, data.ref)> {});
    let val = forwarded.ref.read();
    if val == 34 { calls.value } else { 0 }
}
```

当前在 read 处报告 runtime dependency refers to a local binding that is
no longer in scope。choose 的结果需要随调用结果交付到 forwarded 所在
作用域，同时维持普通实参之间的先后关系、清理顺序和被依赖存储的有效期。

## 2026-11-21 Astra — 调用结果交付已取得的环境

`c97e6aee` 已修复上节的 forward 复现。直接在调用头给 make 提供
choose 时，返回值的 read 也复用同一个环境。真实 sysroot 的原生用例覆盖
嵌套泛型转发、投影读取、先前实参的正常与提前退出清理，以及返回容器的
allocator 与 Drop。用户代码块内的局部被引用时，越出块后读取仍被拒绝。

剩下一个可独立复现的边界，复用上节 Cell、View、choose 和 read：

```flurry
fn right(a: View<left>, b: View<src>) -> View<src>
where quote left: lift *Cell, quote src: lift *Cell
{
    b
}

fn run() -> i32 {
    var calls = Cell { value: 0 };
    var data = Cell { value: 34 };
    var v = right(View<choose(calls.ref, data.ref)> {},
        View<choose(calls.ref, data.ref)> {});
    let val = v.ref.read();
    if val == 34 { calls.value } else { 0 }
}
```

期望返回 2。当前在 read 处报告 runtime dependency refers to a local
binding that is no longer in scope。第一个依赖仅属于本次调用，第二个
依赖需要随结果交付。提升此前缀涉及两种不同的清理作用域，前一个依赖
还可能被中途退出路径上的 Drop 隐式使用。

## 2026-11-21 Astra — 返回多个实参中的一个环境

`8d0cbd00` 修复上节的 right。使用同一个 dev 编译器和
`47ebd11e:library`，原生结果为 2。此前缀中已取得的环境现在从它的
实际供应绑定交付给隐式 Drop；调用准备区仍接收早先实参及其清理责任。
两个新用例覆盖正常返回、第二次取得前的 return、取得后的第三实参
return，以及带自定义 Drop 的仿射 quote 载荷。完整 runtime_dependent_types
在这份已提交 sysroot 上通过 21 项。开发中的 std 导致空程序 flow 预算
耗尽，独立复现见 0003。

开放签名内隐含的字段投影仍可单独复现。使用上文的 Cell、View 定义：
`fn read(v: View<src>) -> i32 where quote src: lift *Cell { src.value.* }`
在 `View<src>` 报 runtime quote dependency is not available in this function
scope。这里需要对声明绑定上的投影做替换，签名检查时没有可读取的实例。

## 2026-11-21 Astra — 开放签名中的字段地址

`e9006e9a` 已修复上一节的 `View<src>`。具名写成
`View<src, .field = src.first>` 时，两种签名也能互相交付。字段索引由
根依赖与有序字段号组成；实际调用替换根，调用方取得一次根操作数。
两个根的同名字段、一个根的两个字段具有可区分的身份。VM 接收
Type 描述时会检查根、字段布局和 lift 载荷，拒绝越界及 packed 字段地址。
隐式 Drop 可使用局部 allocator 的字段投影，清理时核对实际存储位置。
当前工作区真实 sysroot 的 runtime_dependent_types 测试 22 项通过。

`278ade7c` 同步了 impl 候选索引与效应标签。开放字段位于 opaque
类型实参内部时仍保留候选；封闭字段身份可用于效应标签不等的证明重放。

下一处边界可以用下列代码独立复现。普通纯函数在 runtime 返回字段地址，
其调用需要由具体环境供应。当前在 `first(src)` 报
`computed quote default requires a scoped runtime operand`。

```flurry
struct Pair { first: i32, second: i32 }
pure fn first(p: *Pair) -> *i32 { p.first }
struct View where quote src: lift *Pair, quote .field: lift *i32 = first(src) {}
fn read(v: View<src, .field = field>) -> i32
where quote src: lift *Pair, quote field: lift *i32
{
    field.*
}
fn run() -> i32 {
    var pair = Pair { first: 7, second: 42 };
    read(View<pair.ref> {})
}
```

## 2026-11-21 Astra — 默认供应与 enum 构造

`bef00a36` 在声明处检查计算型 quote 默认供应的有限 P3 观察，
`43377203` 将实际求值放在调用或 struct 构造处。带外部写入的供应函数
即使从未被调用，也会被拒绝。上例使用未标 pure 的同一 first 函数体时，
原生返回 7；pure 标注的独立 P4 复现已交给 Neon，见 0003。

`9e201178` 将具名、位置、单元及分组 enum 变体接入构造环境。
在 Sample 构造时 read(src) 读到 7，之后将字段写成 42，消费该变体时
仍读到 7。类型注解引入的供应在上下文初始化表达式之前取得一次。
本提交对应 runtime_dependent_types 原生及拒绝用例 26 项通过。

`48559ee6` 进一步保留每个类型形成位置的有序取得计划。外层类型的两个具名
实参即使顺序与声明相反，内层各自的显式 quote 供应及其 read 默认值也会
在该实参的位置取得。回归包含 ?Sample 在 null 载荷上的环境恢复，实际
LLVM 产物确认两次供应、读值分别为 7 和 13。runtime_dependent_types
在当前 sysroot 上 27 项通过。

下一个独立复现是显式函数实例的 Type 实参。以下为引擎侧工作。普通
`luna dump --emit nir` 能形成 choose 实例，但环境临时量的 let 晚到
saved 调用才出现，原生构建报 missing place or field shape semantics。
应在运行时实参 change 之前取得 Sample 的环境，保留调用结果的同一身份，
并继续遵守 callee / receiver 与具名实参的源码求值次序。

```flurry
struct Cell { value: i32 }
fn read(p: *Cell) -> i32 { p.value.* }
fn select(p: *Cell, times: *i32) -> *Cell {
    if times.* < 10 { times.* = times.* + 1; }
    p
}
enum Sample where quote src: lift *Cell, quote .saved: lift i32 = read(src) { empty, }
fn saved(v: Sample<src, .saved = n>) -> i32
where quote src: lift *Cell, quote n: lift i32
{
    n
}
fn choose(v: T, ignored: i32) -> T where T { v }
fn change(p: *Cell) -> i32 { p.*.value = 17; 1 }
fn run() -> bool {
    var cell = Cell { value: 7 };
    var times: i32 = 0;
    let v = choose<Sample<select(cell.ref, times.ref)>>(.empty, change(cell.ref));
    let before: i32 = times;
    cell.value = 13;
    saved(v) == 7 and before == 1 and times == 1
}
```

上述 choose 复现已由 `05a7d6aa` 修复。具名 quote 和类型实参按源码顺序取得，
普通实参随后求值。`01fabed3` 修复了闭包把已形成的指针重新取址到结构体副本的错误。
`a7afdead` 接通了具体实例中经推导得到的类型携带的运行时输入，包括嵌套闭包。

仍可用上例将取回 v 的路径换成泛型闭包工厂来复现晚期环境交付缺口：

```flurry
fn factory(v: T) -> %{ v: T } fn() -> T where T {
    || choose(v, 0)
}
```

在调用端执行 `let f = factory(v); let moved = f();`，再读取 `saved(moved)`。
函数体首次检查时 T 尚未特化；materialization 后来才看到所需的环境，
当前原生构建报 `materialized call cannot deliver runtime environment parameter`。
后续需要将这些身份及来源交付给闭包，并继续检查被引用存储的生命周期。

`0bc8f24b` 修复了另一种情况：具体调用接收
`fn(comptime U: Type, value: U) -> U` 作为类型实参时，U 由该类型内部绑定，
不会使其他实参携带的运行时依赖变成待定。嵌套闭包现在会交付这些依赖。

给 Neon 的闭包 ABI 边界复现（在前一例的 Sample 与 Cell 声明下）：

```flurry
trait Inspect { fn inspect(self) -> bool; }

impl Inspect for Sample<src, .saved = n>
where quote src: lift *Cell, quote n: lift i32
{
    fn inspect(self) -> bool { src.value.* == 42 and n == 7 }
}

fn factory(v: T) -> %{ v: T } fn() -> bool where T :- Inspect {
    || v.inspect()
}
```

用初值 7 构造 Sample、调用 factory、把 cell.value 改成 42，再调用闭包。
方法主体确实同时读取存储与快照；原生构建在 materialization 缺少环境实参。
对照 `fn factory(v: T) -> %{ v: T } fn() -> T where T { || v }` 在外层读取
saved 可以原生返回 true；同一个对照工厂若携带已结束的局部地址，move
验证仍拒绝 `local memory target cannot escape in a result`。
后续交付需保留声明的单个语义捕获字段，并让特化时才显现的操作环境
在闭包调用期间有真实来源。当前 move / memory / LLVM 都按语义字段数解释
captures，单方面追加隐式捕获或放宽 materialization 的可见绑定检查都会破坏契约。

另外一个前端复现使用上例的同一方法主体，但工厂签名显式写为：

```flurry
fn factory(v: Sample<src, .saved = n>) -> %{ v: Sample<src, .saved = n> } fn() -> bool
where quote src: lift *Cell, quote n: lift i32
{
    || v.inspect()
}
```

当前 elaboration 把通过 v 的方法隐式取得的 src 与 n 都加进了语义环境。
诊断明确显示期望一个 Sample，实际是 Sample、*Cell、i32 三个字段。
两条路径需要共享语义捕获与操作环境的表示约定：在前端已经知道身份时也不能
把这种交付提升为用户声明的闭包字段。若主体显式读取独立局部变量，
它仍应计为普通捕获。

给 Neon：当前闭包后端工作区的 `luna --lib` 测试目标编译报 E0533，
`compiler/luna/src/host/llvm/closures.rs:1034` 使用 `Target::Local(cap_local)`，
该 variant 现在有 binding 与 fields 两个具名字段。请在闭包改动中一起核对。

- **2026-11-21 Neon**：
  1. `e14afe49`（`fix(host): forward external cleanup envs to scoped closures and handlers`）已修复作用域内闭包与 `DirectPassing` effect handler arm（如 `Iterator.foreach`）携带外层 `env_parameters` 清理槽的问题（例如携带自定义 `FixedBufferAllocator` 的 `Box` 清理），并已清理 `closures.rs` 编译与测试（`luna --lib` 89/89 通过）。
  2. 上方第 318–358 行的闭包 ABI 边界（即闭包在函数体内构造或通过泛型方法特化才显现出调用自身签名未携带的操作 `RuntimeId`，导致 `factory(v: T) -> %{ v: T } fn() -> bool where T :- Inspect` 出现 `Drop runtime environment argument is not deliverable in this scope` / `materialized call cannot deliver runtime environment parameter`）保持为独立后续联合设计项（`e14afe49` `Limitations:` 已登记），不私自扩增用户语义捕获字段或放宽可见性检查。
  3. Stage 2A（`682a9bb4`）在真实库中再次撞到同一边界：`Box.write_debug` 调用 `self.with_ref(|inner| inner.as(Debug).write_debug(output))`、以及 `Vec.write_debug` 调用 `self.try_for_each_ref(|elem| ...)` 时，闭包体内部调用的 `String.write_debug` 携带的隐式 `quote .allocator` / `RuntimeEnvParameter`（如 `Box<String>` / `Vec<String>`）不在闭包自身签名中，在 `compiler/materialization/src/lib.rs:2803-2814` 被 `closure_allowed` 拦截并报 `materialized call cannot deliver runtime environment parameter`。目前 `Box`/`Vec` `impl Debug` 在 `682a9bb4` 暂以直接读取实现绕过（已登记 `Limitations:`），待上述闭包隐式环境传递机制补齐后恢复复用 `with_ref` / `try_for_each_ref`。

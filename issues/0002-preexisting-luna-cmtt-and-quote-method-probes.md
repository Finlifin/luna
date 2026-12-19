# 0002: Pre-Existing `luna` Test Baseline & Synthetic Fixture Gaps

- **Status**: Resolved — obsolete — pre-FCU baseline triage record, superseded by the FCU pipeline. Originally: Triage record (unrelated to Phase 2A changes; observed during pre-handoff verification)
- **Baseline reference**: `dev` prior to Phase 2A (`3c166f8b` / `e42f7f4a`)

## 1. Synthetic Fixtures in `compiler/luna/tests/builtin_implementations.rs`

During `cargo test -p luna --test builtin_implementations`, 4 tests passed and 3 failed with:

```text
[E4005] Unresolved identifier bool
```

Failing tests:
- `sysroot_grants_all_six_packages_but_not_the_application` (`L72`)
- `designated_builtin_package_can_implement_a_foreign_trait` (`L150`)
- `package_cli_grants_are_explicit_validated_and_part_of_request_identity` (`L202`)

**Cause observed**: Those inline synthetic test sources use `-> bool` without declaring `typealias bool = .bool'builtin;` (or loading a prelude that binds `bool`), so HIR/name resolution rejects `bool` as unresolved before reaching elaboration/grant checks.

## 2. Other `cmtt` / `quote_functions` / Runtime Text Observations

- `development/repros/native-text-method-provenance.fl` remains an open baseline repro: `pointer_input_layout` rejects native `str` backing-region inputs (`luna test development/repros/native-text-method-provenance.fl --sysroot library`). See `library/STRUCTURE.md:23`.
- Full verification of `cmtt.rs`, `cmtt_methods.rs`, `quote_functions.rs`, `cmtt_storage_world.rs`, and `runtime_dependent_types.rs` is queued once `dev` settles after Astra's `PlannedFunctionInstance` changes land. Any additional pre-existing failures observed there will be appended here with exact test names and failure output.

## 3. Pre-Existing Baseline Failures in Pass 4 Regression Suite

Observed during pre-handoff Pass 4 verification (12/14 targets passed 100%, including `drop` `1003/1003`, `inline_control` `252/252`, `staged_callable_freezing` `73/73`, `trait_phases` `20/20`, `library_std_format` `13/13`, `scoped_comptime_callables` `12/12`, `comptime_inline_loops` `11/11`, `runtime_dependent_types` `8/8`, `collections_and_string` `6/6`, `comptime_pointer_phase` `5/5`, `cmtt_phase_boundaries` `3/3`, `snapshot_contracts` `2/2`):

1. `inline_pattern_observation::lexical_scope_copy_is_bounded_before_retaining_local_domains` (`compiler/luna/tests/inline_pattern_observation.rs:109`, 15/16 passed):
   - Expects diagnostic `"lexical scope type snapshot budget exhausted"`, which was removed in `5758fe5e` (`2026-11-18`, `compiler/elaboration/src/program/block_regions.rs`) when lexical scopes switched to persistent `LocalBindings`.
2. `resources::source_moves_report_cleanup_and_fail_without_copy_evidence` (`compiler/luna/tests/resources.rs:1575`, 364/365 passed):
   - Asserts `analyze(function, policy, 0).unwrap_err().to_string().contains("Budget")`; `collect_const_globals` (introduced in `34bd2425`, called from `compiler/program_verification/src/moves.rs:14060`) exhausts `fuel = 0` inside `nir::visit` and returns lowercase `"expression traversal budget exhausted"` before `Analyzer` runs.

## 模板与局部 Type 成员的引擎复查

三个 test template 子句默认值／约束用例已由 `1e69b882` 修复；
`3abb61bf` 修复未使用的 pure template 丢失抽象 splice 输入。
本轮完整 `test_templates` 114 项通过，亦包含拒绝有副作用 setup 的用例。

host 测试中的 `local_type_members_preserve_value_parameter_domains` 可在
上述改动前后独立复现，Astra 继续跟踪。使用真实 sysroot：

```flurry
struct Outer where flag: bool {
    pub struct Inner {
        pub const FLAG = flag;
    }
}

fn configured(comptime flag: bool) -> bool {
    const Container = Outer<flag>;
    const result = Container.Inner.FLAG;
    result
}

fn run() -> bool { configured(true) and not configured(false) }
```

`luna check` 在 `Container.Inner` 处报告
`captured comptime value contains an unbound invocation slot`，
去掉两次调用也在定义处失败。同一源码直接写
`const result = Outer<flag>.Inner.FLAG;` 可以原生运行并返回 true。
保留别名、将 flag 改成固定 true 也可通过检查。需保留所属调用帧直至
该 Type 的普通 comptime 实参就绪，并继续检查不依赖该值的成员与访问权限。

`f305feed` 已修复上述局部 Type 别名问题。带 `T, flag: T` 的父声明经
两级局部别名访问继承字段，在 O0、O3 上都通过了两次不同实参的原生调用。
完整工作区 sysroot 上的原例也返回 true。

另外一个引擎复现是 `host::conditional_constants_keep_tuple_and_type_evidence`。
下面源码的定义检查通过，单独实例化 true 也通过。仅实例化 false 会在 T 的
使用处失败。将后两行换成 `const result = checked(value); result`（checked
是普通接收 bool 的 comptime 函数）会报该实参在本次 invocation 不可用。
失败路径已经产生发散的 runtime else，但实例仍在准备只属于成功路径的
后续 computation。修复时须保留定义侧对成功路径和 else 的类型与阶段检查。

```flurry
fn configured(comptime flag: bool) -> bool {
    const (T, value) if value = (bool, flag) else { return false; };
    let checked: T = value;
    checked
}
```

`4089d99f` 已修复上例。同一失败实例可以接收不同的 runtime fallback，
成功实例可继续调用需要成功绑定的 comptime 函数。原生测试覆盖 return、
break、continue；真实 sysroot 的元组、Type 注解与后续调用组合在 O3 返回 true。

另有两条独立复现，均由 Astra 继续处理。共用以下生产者：

```flurry
comptime fn checked(value: bool) -> bool { assumes value; true }
```

- 普通 runtime 函数 `fn run() -> bool { const found if found = false else { return true; }; const answer = checked(found); answer }`
  仍试图读取不存在的成功绑定。需要在这个词法环境中检查成功路径的源代码，
  同时保持闭合函数现有的调用身份与 ABI。
- `fn configured(comptime flag: bool) -> bool { do { const found if found = flag else { return true; }; }; const answer = checked(flag); answer }`
  的 false 实例在外层语句得到 ProgramContractRejected。块内的 return 已经选定，
  离开内层 do 块时还需要将这次选择导致的退出传给外层。普通 runtime
  return 后的源码仍须保持原来的检查规则。

`61c1370c` 修复了上述嵌套 do 块，`57858f6c` 同时把退出依据传过
runtime if 的条件和可到达的分支。两种复现都已用真实 sysroot 在 O3
构建运行。普通 return 后仅在不可达分支中出现的条件 const 不会免除外层检查。

普通 runtime 函数的复现仍会读取缺席的 found。另可在下面的例子中独立
复现 when 与 match 的汇合问题。把 when 换成等价的 if／else 即可运行；
把它换成对 side 的 true／false 两臂 match 会得到同一 ProgramContractRejected。
这三种写法都在成功路径检查 checked(flag)，失败路径应直接返回。

```flurry
comptime fn checked(value: bool) -> bool { assumes value; true }
fn configured(comptime flag: bool, side: bool) -> bool {
    when {
        side => { const v if v = flag else { return true; }; },
        else => { return false; },
    };
    const answer = checked(flag);
    answer
}
fn run() -> bool { configured(false, true) and not configured(false, false) }
```

`64e71e54` 与 `37aeaf3c` 分别修复上述 when 和 match 复现。两者共用
真实 sysroot 在 O3 原生运行，结果为 true。when 后续条件中的局部 const
现在也会先做定义检查。match 测试另覆盖选择器退出、运行时调用的返回值、
名义枚举、被遮住的模式，以及未知 guard／覆盖预算耗尽时保留检查。

仍然独立复现两项：前述闭合 runtime 函数在失败路径读取 found；运行时
match 的整体结果类型仍汇总所有已检查的臂。以下程序的 false 实例选择
return，仍会在 answer 处得到 ProgramContractRejected。将 false 臂改为
发散后就能观察到前述修复。处理时需让不可达臂继续接受源级检查，并保留
选择器、模式与 guard 的运行时求值和资源清理。部分已知的聚合选择器与
无法精确解释的模式目前也可能无法证明某臂可到达。

```flurry
comptime fn checked(value: bool) -> bool { assumes value; true }
fn configured(comptime flag: bool) -> bool {
    true match {
        true => { const found if found = flag else { return true; }; },
        false => {},
    };
    const answer = checked(flag);
    answer
}
```

2026-11-21 Astra，dev `e58d4ca8`。上例的 false 实例现在原生返回
true。开放定义和实例按源码顺序判断哪些臂有机会运行，完整源码仍检查类型与
穷尽性。运行时选择器、模式绑定及 guard 保留在 residual 中。真实 sysroot
的 LLVM O3 用例还检查了枚举 payload 中有副作用的调用只运行一次。
有机会正常结束的 guard 分支依然会触发后续 const 的契约检查。

闭合 runtime 函数的独立复现仍成立。没有开放参数时，失败选择后的
`checked(found)` 仍报 required comptime input is not available。

2026-11-21 给 Neon：host 测试 native_closure_capture_state_survives_conditional_consumption
的第二个用例在 HIR lowering 单独就报 E4005。host-closure-consume.fl 里
let callback 的闭包以右花括号结尾，测试替换出的下一行以 (do {callback})
开头，解析器把它接在 initializer 后面。在该声明的右花括号后加分号，
同一个 HIR-only 输入即通过。这与后续的 elaboration 和资源跟踪无关。

2026-11-21 Astra，dev `eab7993e`。上面闭合 runtime 函数的复现已经
原生返回 true。闭合声明继续按原签名交付给调用者，首次需要省略成功
路径时按声明检查源码。pure 定义的普通行为和实际 residual 分别验证；
未选分支写入调用者地址仍拒绝。真实 sysroot + LLVM O3 下，经函数值
间接调用、编译期选择纯函数值、提前返回与 Drop 的组合返回 (bool true)。

剩余的独立最小例：把同一函数体放进局部 runtime 闭包后，
`fn run()->bool {let choose=||{const found if found=false else {return true;};
const answer=checked(found);answer};choose()}` 仍在 checked(found)
报告 required comptime input is not available。闭包的定义检查必须使用
自身的捕获、参数和返回目标；引用外层函数的区域记录不能证明这个闭包。

2026-11-21 Astra，dev `b3b2656f`。上面局部闭包的最小例已原生返回
true。外层 comptime 参数可经嵌套闭包参与选择。闭包自己的参数、return、
实际捕获与 Drop 都有宿主回归。纯函数内带显式无捕获函数类型的闭包仍有
独立边界，下面这个例子的普通行为检查会要求为未选分支保留捕获，而实际
实例可以用空环境。后续要使行为检查能表达这一区别，同时保留 P4 证据。

```flurry
pure fn read(unused: bool) -> bool {
    let call: fn() -> bool = || {
        const true = true else { return unused; };
        true
    };
    call()
}
```

2026-11-21 Astra，dev `b8991fc8`。Type 结果契约在定义处检查 match 时，
现在会计入失败 guard 和嵌套 pattern 计算对外层绑定的写入。真实 sysroot
上的另一个独立问题是，带显式子句实参的调用在 defer 参数上丢失生产者
已经声明的结果保证。下例在 `tuple_enumerate` 报缺少 tuple 保证：

```flurry
pure comptime fn Shape(T: Type) -> R: Type
where one: bool, ensures Type.predicates.is_tuple(R)
{
    if one { Tuple<T> } else { Tuple<T, T> }
}

fn consume(comptime X: Type, ...values: defer Shape<true>(X)) -> bool {
    inline for value in values'tuple_enumerate { };
    true
}

fn run() -> bool { consume(bool, false) }
```

同一二进制下，直接在 comptime 比较 `Shape<true>(bool) == Tuple<bool>`
与 `Shape<false>(u8) == Tuple<u8, u8>` 的合取实际返回 true。去掉
`one` 子句、生产者直接返回 `Tuple<T>` 并改用 `defer Shape(X)` 后，
相同消费者通过定义检查。此项由 Astra 接续处理；无需改库接口。

2026-11-21 Astra，dev `6b1314b2`、`3e3dd1c5`。上例已用
`b8991fc8` 的完整 library 经 LLVM O3 构建并原生返回 true。
带值子句的结果保证现在同时用于 defer 变参、comptime 函数中的延迟注解
和转发函数的返回值检查。真实 sysroot 用例覆盖 `Domain: Type, mark: Domain`
这样的依赖子句与错误的 mark 身份。若只能检查注解的调用描述，尚无实参
身份时可传递只依赖结果自身的保证。当前工作区的 host-println.fl 也已原生运行。

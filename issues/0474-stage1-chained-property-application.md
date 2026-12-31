# 澄清普通调用后接属性块的语义，并改进 Stage-1 的 E2901 诊断

## 复现

在 Luna 仓库根目录复现。源码基线为 `cc8fbad29`，编译器来自 `f633c94ee` 的自举，在 Linux x86-64 上运行。下文用 `S1=target/bootstrap-28df3b8bc/stage1`，其他检出可换成对应的 Stage-1。

在 `target/copper/dsl/` 下新建以下两个文件。

`package.fl`

```flurry
pub const PACKAGE = {
    namespace: "lang.flurry.tests",
    name: "probe_dsl",
    version: "0.1.0",
    entry: "main.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        copper_ui: { namespace: "lang.flurry.packages", version: "^0.1.0", path: "../../../packages/copper_ui" },
    },
}
```

`main.fl`

```flurry
use copper_ui.button;

pub fn main() -> i32 {
    let b = button("Save") { tag: 3usize }
    if b.properties().tag == 3usize { 0i32 } else { 1i32 }
}
```

```bash
"$S1" build target/copper/dsl --sysroot library -j 4 -Z backend=tpde -O 0 -o target/copper/dsl/bin
```

## 实测与对照

- 第 4 行的 `button("Save") { tag: 3usize }` 报 `E2901 arguments do not match the callable signature`，编译退出 1。
- 换成 `let b = button { "Save", tag: 3usize }`，构建和运行均退出 0。
- 单独调用 `button("Save")` 并检查 `tag.is_none()` 同样成功。

## 需要确认的边界

[语法](../docs/grammar/syntax) 分别定义 `application` 和 `extended_application`。[参数文档](../docs/functions/parameters.md) 说明了同一个花括号内如何收集位置项和属性。没有据此确认 `f(x) { k: v }` 必须合并为一次调用。[Copper 的 button](../packages/copper_ui/src/dsl.fl) 返回 `UiNode`，外层应用也可能是在调用这个返回值。因此当前记录的是语义与诊断问题，不能直接认定后一种拼写合法。

## 验收

明确两个后缀是否构成两次应用。若分属两次，错误应指出第二次应用的接收类型和属性块位置，给出单次扩展应用的写法。若设计允许合并，补充通用规则与求值顺序，验证每个实参只求值一次。两种情况下都要保留返回可调用对象时的合法调用、重复属性拒绝以及条件头与块的语法边界。

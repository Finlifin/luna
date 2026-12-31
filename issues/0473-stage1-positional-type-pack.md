# Stage-1 拒绝按位置收集 where 子句中的类型变参

## 复现

在 Luna 仓库根目录复现。源码基线为 `cc8fbad29`，编译器来自 `f633c94ee` 的自举，在 Linux x86-64 上运行。下文用 `S1=target/bootstrap-28df3b8bc/stage1`，其他检出可换成对应的 Stage-1。

将以下代码保存到 `target/pack.fl`。只需要 sysroot，不依赖 Lava。

```flurry
use meta;

fn count() -> usize where ...Ps: meta.List<Type> {
    Ps.len().as(usize)
}

pub fn main() -> i32 {
    if count<u8>() == 1usize { 0i32 } else { 1i32 }
}
```

```bash
"$S1" build target/pack.fl --sysroot library -j 4 -Z backend=tpde -O 0 -o target/pack
```

## 实测与对照

- 编译退出 1。第 8 行 `count<u8>()` 报 `E2202 invalid type in expression`。
- 只改为 `count<.Ps = [u8]>()`，构建和运行都退出 0。
- 实际消费者 [Lava 扩展安装](../demos/copper/lava_core/src/plugins.fl) 的 `Kernel.with_plugins<catalog.Document>()` 同样报错，传 `<.Ps = [catalog.Document]>` 成功。

## 预期与验收

依据[参数收集与命名直接供应](../docs/functions/parameters.md)，检查显式泛型位置实参到变参槽的收集，以及收集后在函数体内的类型替换。传入单个类型应收集成长度为 1 的列表，保持声明顺序和类型身份。当前证据未定位失败阶段。

覆盖空包、单类型、多类型、具名整包，以及转交给另一个泛型函数。重复供应或将非法实参混入包仍要拒绝。验收包含独立用户函数和真实插件调用，不能为某个列表类型或方法名引入特判。

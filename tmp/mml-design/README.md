# 用 Flurry 写证明，编译时执行 MmL

建议采用 **V3 的交付接口，先实现 V2 的检查器，用 V4 检验能否继续缩小可信基**。写证明的人只需调用 Flurry 函数。证明程序可以搜索、回溯、调用外部工具，最终交给内核的只有一条有限、无跳转的推导。内核执行到末尾，恰好证明本次要求的命题，编译器才解除这一项义务。

这是放在 `tmp/` 的设计实验。现行 [程序安全等级](../../docs/program-verification/safety.md)、[契约](../../docs/resource-management/contracts-and-verification.md) 和 [OSL 设计](../../docs/program-verification/design-vision.md) 保持原义。示例可在仓库现有 Stage-0 luna 上执行，尚未接入 compiler-neo。

## 先试一次

[demo.fl](demo.fl) 里的这段是实际 Flurry。令 `target` 表示一组目标状态，`region` 表示一个上界。若目标都在其中，且所有能一步进入该区域的状态也在其中，就能证明所有**有限步可达目标的起点**都在其中。

```flurry
let target = atom(0u32);
let region = atom(1u32);
let goal = Goal { body: reaches(target), upper: region };
let facts: meta.List<Inclusion> = [
    Inclusion { lhs: prev(region), rhs: region },
    Inclusion { lhs: target, rhs: region },
];
let code = prove_reach(target, region, facts);
require_proof(goal, facts, code);
```

在仓库根目录执行以下命令。第一条只跑正例，第二条同时检查拒绝原因。输出和生成的反例留在本目录的 `logs/` 中。

```sh
bash tmp/mml-design/check.sh
python3 -B tmp/mml-design/verify.py
```

试着只把 `goal` 里的 `reaches(target)` 改成 `reaches(atom(2u32))`。生成器仍可成功，旧推导也依然合法，但最终核对会报 `proof: wrong goal`。再把两个前提和待证目标一起改成另一个成立的定理，局部检查就会通过。**谁有权指定要证什么**，决定了编译器能从这次成功中获得什么保证。

## 四次设计迭代

| 版本 | 用户交付什么 | 谁确定目标 | 最值得保留的部分 | 仍需信任的关键环节 |
|---|---|---|---|---|
| [V1 在线构造](iterations.md#v1) | 受保护的定理值 | Flurry 调用者 | 写起来像普通函数组合 | VM 对值、作用域和调用的实现 |
| [V2 独立重放](iterations.md#v2) | 前提、命题和推导 | 证书作者 | 可缓存、可移植的证据 | 内核及所选理论，尚无程序保证 |
| [V3 编译器给题](iterations.md#v3) | 针对指定任务的推导 | 编译器从具体 IIR 生成 | 用户扩展自动化，编译器掌握交付 | IIR 到验证条件的翻译 |
| [V4 在逻辑内解释 IIR](iterations.md#v4) | 语义定理的实例及推导 | 固定模板引用具体程序数据 | 将验证条件生成器移出可信基 | 程序编码、语义对应、交付检查 |

[内核与 DSL](kernel.md) 给出最小片段、逐条执行、绑定和证明组合。[编译器接入](integration.md) 给出真实义务的来源、OSL、多出口、缓存与失败传播。[实验结果](evidence.md) 区分已运行的部分与设计推演。

核心取舍是让 **Flurry 可以编写任意证明策略，只有检查器可以认可推导，只有任务的发起者可以解除义务**。这三件事可以在一次编译中完成。

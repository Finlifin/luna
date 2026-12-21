# 安全等级

系统编程语言需要在安全保证与底层控制之间取得平衡。传统的二分法——要么全部安全、要么允许一切——无法同时满足应用层的可靠性需求和内核层的精确控制需求。因此，Flurry 为函数和代码块提供三个安全等级，每个等级对应不同的静态检查强度和使用场景。等级之间有明确的边界规则，从而在同一代码库中共存。

## safe（默认）

不加任何关键字标注的函数和块处于 safe 等级，这是日常编程的默认选择。

safe 代码受到以下静态保证：

- **仿射类型**：源自线性逻辑，仿射类型通过限制值的使用次数来防止资源泄漏和重复释放。非 `Copy` 值至多消耗一次；满足契约的观察可以重复，清理兑现剩余责任。
- **可达性分析**：指针必须在其指向数据的生命周期内使用，防止悬垂指针。
- **副作用追踪**：通过效应系统显式标注函数的副作用，编译器对效应传播进行静态检查。
- **检查位置**：safe 的全部检查在 normalized IR 上完成，包含隐式清理和调用契约。

```flurry
fn process(data: *Config) -> String {
    data.name.clone()
}
```

## `unsafe`

在函数或代码块上标注 `unsafe`，显式 opt-out 编译器的部分静态检查：

```flurry
unsafe fn raw_memcpy(dst: *u8, src: *u8, len: usize) {
    -- 指针算术、无边界检查的访问等底层操作
}

fn safe_wrapper(dst: *u8, src: *u8, len: usize) {
    -- 调用 unsafe 函数需要在 unsafe 块内
    unsafe {
        raw_memcpy(dst, src, len);
    }
}
```

`unsafe` 的合理使用场景：

- 系统调用和驱动接口
- FFI（与 C 库交互）
- 特定数据结构的底层实现（如锁无关的并发容器）
- 性能敏感的内部路径

**原则**：`unsafe` 不意味着"无规则"。开发者有责任在 `unsafe` 边界处手动维护那些编译器不再强制执行的不变量，并通过文档说明。`verified` 等级可以通过相应证明交付这些不变量。

接口也可以把不变量交给实现者。[unsafe trait](../traits/declarations.md#实现者承担的不变量) 要求实现者通过 `unsafe impl` 或 `unsafe derive` 明确承担义务。方法主体中的不安全操作仍须遵守函数与块的边界。

除直接的裸指针解引用、FFI 与 `unsafe fn` 外，以下语言与标准库边界同样受 `unsafe` 门禁保护：

- **目标指令集特性（`^attrs.compilation.target_feature`，DR-0017）**：启用目标基线之外 ISA 特性的函数可声明为安全 `fn`，但调用点若未静态满足 `callee.features ⊆ caller.features ∪ target.baseline_features`，必须放入 `unsafe { ... }` 块中（由调用方承担硬件特性探测责任）；禁止将该类函数安全转换为普通安全函数指针，禁止与 `^attrs.compilation.inline_always` 混用，且编译器按目标架构白名单在编译期校验特性名。
- **显式栈池契约（`std.runtime.StackPool`，DR-0018）**：`StackPool` 为 `pub unsafe trait`，实现者须保证 `acquire_stack(*self, min_bytes) -> &self !StackPoolErr StackSlot` 交付独占、对齐、未释放且带溢出保护或已证明栈界的执行栈，并通过 `&self` 可达性防止栈槽或逃逸续体活过池本身；无保护页 `BoundedStackPool` 在后端机器级栈界证明尚未落地前须以 `unsafe fn` 构造，而 `GuardedStackPool` 在无法建立硬件 `PROT_NONE` 保护页时必须返回 `StackPoolErr.GuardPageSetupFailed`，绝不静默降级为无保护页堆内存。

## `verified`

在函数上标注 `verified`，要求编译器对函数的行为进行更强的形式化验证：

```flurry
verified fn checked_increment(value: u32) -> result: u32
where requires value < 4294967295u32,
    ensures result == value + 1
{
    value + 1
}
```

`verified` 函数通过 `requires`（前置条件）、`ensures`（后置条件）、`outcomes`、`invariant`、`decreases` 等子句以及 `asserts` 与 `'unfold`/`'fold` 视图提示声明逻辑规范（各验证子句与语句均支持附加 `:label` 便于诊断定位）。实现证明在 **host pipeline IIR（具体实例）** 上兑现；泛型 `verified fn` 按具体实例检查，由库作者自行编写 test case 触发实例化验证。调用方依照声明契约检查入口及后续操作；相关实现证明失败时，不得交付依赖它的程序。

形式化基底为 **Outcome Logic + Separation Logic（OSL）**；代数组合方面仅支持 **direct passing** 风格的代数效应，非 direct passing 代数效应与 `verified` 的边界通过 `assumes`（渐进验证 / 运行时验证）沟通。

`verified` 主要面向需要高可信度的核心组件：密码学原语、内核关键路径、金融逻辑等。完整的一般程序验证、渐进验证与结构化程序观测（SPO）规划留待自举后实施，见[程序验证与结构化程序观测构想](design-vision.md)。

safe 调用 verified 不改变自己的检查载体；契约与证明依赖的交接见[契约、推导与验证](../resource-management/contracts-and-verification.md)。

## 等级之间的调用规则

| 调用方 → 被调方 | safe | `unsafe` | `verified` |
|----------------|----------|----------|------------|
| safe       | ✓        | 需要 `unsafe { }` 块 | ✓（兑现入口契约并保留实现证明依赖） |
| `unsafe`       | ✓        | ✓        | ✓ |
| `verified`     | ✓（需证明调用满足前置条件） | 需要 `unsafe { }` 块并提供证明 | ✓ |

## 安全哲学

Flurry 的安全等级体系体现了以下设计理念：

1. **分层控制**：不同场景需要不同程度的保证。一刀切的"全部 safe"无法满足系统编程需求；一刀切的"允许一切"则丢失了工程价值。
2. **显式边界**：`unsafe` 必须明确标注，不能无声地在代码中扩散。这使代码审查和安全审计有明确的聚焦点。
3. **可验证的 `unsafe`**：`verified` 等级提供了一条将 `unsafe` 代码纳入形式化保证的路径，使"先写 unsafe，后验证"成为可行的工程流程。

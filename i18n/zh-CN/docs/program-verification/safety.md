# 安全等级

**语言：** [English](../../../../docs/program-verification/safety.md) · 简体中文

系统编程语言必须在严格的安全保证与精确的底层控制之间取得平衡。简单的二元划分——要么处处强制受限，要么完全放弃静态约束——无法同时满足业务代码的工程可靠性需求与操作系统内核、驱动、硬件加速层的底层控制需求。因此，Flurry 为函数与代码块设立三个明确的安全等级：`safe`（默认）、`unsafe` 与 `verified`。每个等级对应明确的静态检查强度、检查载体与边界交接规则，使三类代码能够在同一工程中清晰共存、互不污染。

---

## 一、`safe`（默认）

不加任何安全修饰关键字的函数与代码块默认处于 `safe` 等级。这是日常开发、库接口设计与应用逻辑的默认选择。

### 静态安全保证

`safe` 代码受以下四项核心静态保障约束：

1. **仿射类型（Affine Types）**：源自线性逻辑，通过限制非 `Copy` 资源值的使用次数从类型层根除资源泄漏与重复释放。非 `Copy` 值至多被移动消耗一次；满足契约的只读观察可重复进行，作用域退出时由编译器插入的隐式清理（`Drop`）兑现剩余资源责任。
2. **可达性分析（Reachability Analysis）**：所有指针与借用视图都必须在指向数据的有效生命周期与存活区域内使用，从静态阶段杜绝悬垂指针与越界逃逸。
3. **副作用追踪（Effect Tracking）**：函数通过效应系统显式声明自身引发的副作用，编译器对效应的传播与处理执行静态核对，杜绝隐藏的全局状态扰动或未处理控制效应。
4. **检查位置**：`safe` 等级的全部静态检查都在 **normalized IR** 上完成，覆盖编译器展开后的隐式清理路径与调用契约。

```flurry
-- 默认处于 safe 等级：借用输入配置，返回新分配的所有权字符串
fn process(data: *Config) -> String {
    data.name.clone()
}
```

---

## 二、`unsafe`

在函数签名或代码块上标注 `unsafe`，用于显式 opt-out 编译器的部分静态检查，以执行底层系统原语或无法由 `safe` 确定性片段自动证明的操作：

```flurry
unsafe fn raw_memcpy(dst: *u8, src: *u8, len: usize) {
    -- 指针算术、无边界检查的裸内存拷贝等底层操作
}

fn safe_wrapper(dst: *u8, src: *u8, len: usize) {
    -- 在 safe 函数中调用 unsafe 函数必须包裹在显式 unsafe 块内
    unsafe {
        raw_memcpy(dst, src, len);
    }
}
```

### 合理使用场景

- 操作系统调用（syscall）与硬件驱动寄存器接口；
- FFI（与 C ABI 或外部二进制库交互）；
- 特定底层数据结构实现（如侵入式链表、自定义分配器、锁无关并发容器）；
- 经过不变量审查的性能敏感内部热路径。

### 核心责任原则

`unsafe` **不意味着“无规则”**。开发者必须在 `unsafe` 边界处手工维护编译器不再自动强制执行的所有内存、对齐、别名与生命周期不变量，并在接口文档中明确记录这些前置条件；在更高可靠性要求下，可通过下述 `verified` 等级以形式化证明接管并交付这些不变量。

### `unsafe trait` 与实现者义务

安全不变量不仅存在于调用点，也可由接口契约交给实现者承担。[unsafe trait](../traits/declarations.md#实现者承担的不变量) 要求实现者通过 `unsafe impl` 或 `unsafe derive` 显式签收并承担接口不变量义务。需注意：`unsafe impl` 仅代表实现者对 trait 级别不变量负责，并不自动放开方法体内的不安全操作权限——方法体中执行裸指针解引用或调用 `unsafe fn` 仍须遵守函数与 `unsafe { ... }` 块的边界规则。

```flurry
pub unsafe trait AlignedBlock {
    fn base_addr(*self) -> usize;
    fn byte_len(*self) -> usize;
}

pub struct StaticPage {
    raw_ptr: usize,
    size: usize,
}

-- 实现者通过 unsafe impl 签收 AlignedBlock 的对齐与独占不变量
unsafe impl AlignedBlock for StaticPage {
    fn base_addr(*self) -> usize {
        self.raw_ptr.*
    }

    fn byte_len(*self) -> usize {
        self.size.*
    }
}
```

### 语言与标准库中的关键 `unsafe` 门禁边界

除直接的裸指针解引用、FFI 外部调用与 `unsafe fn` 外，以下语言机制与标准库协议同样受 `unsafe` 门禁严格保护：

#### 1. 目标指令集特性（`^attrs.compilation.target_feature`，DR-0017）

- 启用目标基线之外 ISA 特性（例如在通用 x86-64 基线上启用 `avx2` 或 `avx512bw`）的函数本身可以声明为安全 `fn`；
- 但在调用点，若静态无法满足 `callee.features ⊆ caller.features ∪ target.baseline_features`，调用必须放入 `unsafe { ... }` 块中，由调用方承担运行时 CPU 硬件特性探测责任；
- 禁止将此类带额外目标特性的函数安全转换为普通安全函数指针；
- 禁止与 `^attrs.compilation.inline_always` 混用，防止把高阶 ISA 指令静默内联到未探测硬件特性的调用者中；
- 编译器在编译期依据目标架构白名单严格校验所声明的特性名称，拒绝拼写错误或非法特性。

```flurry
^attrs.compilation.target_feature("avx2")
fn fast_scan_avx2(buf: Slice<u8>, needle: u8) -> ?usize {
    -- AVX2 向量化扫描内核
    scan_scalar_fallback(buf, needle)
}

fn find_byte(buf: Slice<u8>, needle: u8) -> ?usize {
    if cpu_supports_avx2() {
        -- 调用方在运行时探测硬件支持后，于 unsafe 块内进入特性门禁函数
        unsafe {
            fast_scan_avx2(buf, needle)
        }
    } else {
        scan_scalar_fallback(buf, needle)
    }
}
```

#### 2. 显式栈池契约（`std.runtime.StackPool`，DR-0018）

- `StackPool` 定义为 `pub unsafe trait`，实现者必须保证 `acquire_stack(*self, min_bytes) -> &self !StackPoolErr StackSlot` 交付独占、满足架构对齐、未提前释放、且具备硬件溢出保护或已证明栈界的执行栈，并通过 `&self` 可达性注解静态防止栈槽或逃逸续体活过栈池本身；
- 无硬件保护页的 `BoundedStackPool` 在后端机器级栈界证明落地前必须通过 `unsafe fn` 构造；
- 带保护页的 `GuardedStackPool` 在无法建立硬件 `PROT_NONE` 保护页时，必须返回错误 `StackPoolErr.GuardPageSetupFailed`，**绝不**静默降级为无保护页的普通堆内存。

---

## 三、`verified`

在函数上标注 `verified`，要求编译器依据显式声明的逻辑规格对函数行为执行更强的形式化验证：

```flurry
verified fn checked_increment(value: u32) -> result: u32
where
    requires:no_overflow value < 4294967295u32,
    ensures:incremented result == value + 1u32,
{
    value + 1u32
}
```

### 规格语法、验证载体与形式化基底

- **逻辑规格与诊断标签**：`verified` 函数通过 `requires`（前置条件）、`ensures`（后置条件）、`outcomes`（多出口结果规范）、`invariant`（循环不变量）、`decreases`（终止下降量）等子句，配合函数体内的 `asserts`、`assumes` 以及 `'unfold` / `'fold` 视图提示声明完整规范。所有验证子句与语句均支持附加 `:label` 诊断标签（如 `requires:no_overflow`、`ensures:incremented`），便于失败定位。
- **具体实例证明载体**：实现证明在 **host pipeline IIR（具体实例）** 上兑现；泛型 `verified fn` 按具体实例化类型与目标布局检查，由库作者编写 test case 触发关键实例化的验证。调用方依据声明契约检查入口及后续操作；一旦被依赖的 `verified` 函数实现证明失败，编译器不得交付依赖它的最终产物。
- **OSL 基底与代数效应边界**：形式化基底为 **Outcome Logic + Separation Logic（OSL）**。在代数效应方面，`verified` 仅支持 **direct passing** 风格的代数效应；非 direct passing（一般可恢复 delimited continuation）效应与 `verified` 之间的跨边界交互必须通过 `assumes` 衔接，由渐进验证与运行时验证基础设施承担动态核验。
- **典型适用场景与演进路线**：`verified` 主要面向密码学原语、操作系统内核关键路径、协议状态机与金融核心逻辑等高可信组件。完整的一般程序验证、渐进验证与结构化程序观测（SPO）引擎留待编译器自举后实施，详见[程序验证与结构化程序观测构想](design-vision.md)与[Lean 语义与 OSL 验证设计](lean-osl.md)。

`safe` 函数调用 `verified` 函数不会改变调用方自身在 normalized IR 上的检查载体；跨等级的契约交接与证明依赖传播规则见[契约、推导与验证](../resource-management/contracts-and-verification.md)。

---

## 四、安全等级对比与跨等级调用规则

### 三等级核心特征对比

| 维度 | `safe`（默认） | `unsafe` | `verified` |
|---|---|---|---|
| **核心保证** | 仿射所有权、可达性、效应安全 | 开发者手工维护底层不变量 | OSL 空间内存与多出口功能正确性证明 |
| **主要检查载体** | Normalized IR | 仅保留基础类型/词法/边界检查 | 具体 Host Pipeline IIR |
| **代数效应支持** | 完整支持 | 完整支持 | 仅支持 direct passing；其余经 `assumes` 边界衔接 |
| **典型场景** | 日常业务、通用标准库与生态库 | 驱动、FFI、底层容器与 ISA 内核 | 密码学、内核关键路径、安全协议与高可信模块 |

### 等级之间的调用矩阵

| 调用方 \ 被调方 | `safe` | `unsafe` | `verified` |
|---|---|---|---|
| **`safe`** | ✓ | 需要 `unsafe { ... }` 块 | ✓（兑现入口契约并保留实现证明依赖） |
| **`unsafe`** | ✓ | ✓ | ✓ |
| **`verified`** | ✓（需证明调用满足被调方前置条件） | 需要 `unsafe { ... }` 块并提供相应形式化证明 | ✓ |

### 典型跨等级边界示例

```flurry
-- 合法：safe 函数调用 verified 函数，只需满足其声明的入口契约
fn safe_caller(x: u32) -> u32 {
    if x < 4294967295u32 {
        checked_increment(x)
    } else {
        x
    }
}

-- 拒绝：safe 函数直接调用 unsafe fn 而未包裹 unsafe 块
fn bad_caller(dst: *u8, src: *u8, len: usize) {
    raw_memcpy(dst, src, len);
}
```

### `unsafe` 封装边界审查清单

在用 `safe` 公开接口封装内部 `unsafe` 实现时，应逐项核对：

1. **前置条件闭合**：所有底层指针有效性、对齐、长度界限与生命周期约束是否都已通过 `safe` 类型系统（如 `Slice<T>`、`&self` 可达性）或运行时边界检查彻底覆盖？
2. **最小 `unsafe` 范围**：是否将 `unsafe { ... }` 块收紧到真正执行不安全原语的最小语句集合，而非把整段业务逻辑标成 `unsafe fn`？
3. **失败路径安全**：若函数在 `unsafe` 操作中途通过 `!` 返回错误或发生清理，部分初始化对象与借用状态是否仍保持仿射清理安全？
4. **演进为 `verified`**：对于高价值底层核心原语，不变量是否已按 `requires` / `ensures` / `separated` 清晰记录，便于自举后平滑升级为 `verified fn`？

---

## 五、安全哲学

Flurry 的三层安全等级体系体现了以下三项核心设计理念：

1. **分层控制（Layered Control）**：不同工程场景需要不同强度的保障。一刀切的“全部 `safe`”难以直接覆盖裸硬件、自定义分配器与 ISA 向量内核；一刀切的“允许一切”则会使大型系统的内存与资源缺陷防不胜防。分层机制让每一层承担最匹配其成本收益的约束。
2. **显式边界（Explicit Boundaries）**：`unsafe` 必须以关键字和代码块明确标出，绝不能在调用图中静默扩散。这使得代码评审、安全审计与回归追踪都能精准聚焦在有限的受控边界内。
3. **可验证的 `unsafe`（Verifiable `unsafe`）**：`verified` 等级打通了一条将底层 `unsafe` 实现逐步纳入形式化保证的演进路径，使“先以受控 `unsafe` 构建高性能内核，再通过 OSL 规范逐块验证并收紧不变量”成为切实可行的工程流程。

## 相关规范

- [程序验证与结构化程序观测构想](design-vision.md) — OSL 验证器、渐进验证与 SPO 总体设计
- [Flurry 的 Lean 语义与 OSL 验证设计](lean-osl.md) — 形式化研究模型与渐进检查计划
- [契约、推导与验证](../resource-management/contracts-and-verification.md) — 跨等级契约交接与证明依赖传播
- [接口声明与契约](../traits/declarations.md) — `unsafe trait`、`unsafe impl` 与实现者不变量

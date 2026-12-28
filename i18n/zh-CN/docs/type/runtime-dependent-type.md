# 运行时依赖类型

**语言：** [English](../../../../docs/type/runtime-dependent-type.md) · 简体中文

## Intro

在高性能系统编程（例如数据导向设计 DOD、SoA 列式存储、竞技场分配器与图/IR 索引表）中，程序经常希望一个句柄或索引在内存中**只保存一个紧凑的 32 位整数**，同时在编译期又能够精确知道“这个整数索引究竟归属于哪一块具体的存储对象”，或者“这个容器究竟使用哪一个运行时分配器释放内存”。

Flurry 借鉴依赖类型（dependent type）的思想，允许类型参数直接绑定具有稳定身份的**运行时对象**。这种机制在类型层面清晰地区分了两个完全独立的问题：

- **身份与上下文归属**：这个值必须在哪一个运行时对象（环境）中解释与操作？
- **本体内存表示**：这个值自身在内存中占据多少字节？

依赖一个运行时对象，**绝不**意味着每个值本体都要额外塞进一个指针，也**绝不**意味着该值变成动态大小类型。类型记录依赖关系，操作在执行时从合法的外部环境取得所需对象；由此，程序既能享受强静态隔离（防止把属于存储 A 的索引误用于存储 B，或用分配器 A 释放分配器 B 的内存），又能保持紧凑、零冗余指针的底层数据布局。

## 语法

与运行时依赖参数、域提升和环境载体相关的局部产生式如下：

~~~text
quote_decl_clause -> quote decl_clause
type_bound_decl_clause -> id: expr
lift_type -> lift expr
normal_form_head_application -> expr<argument*>
closure_type -> %expr expr
~~~

参数与子句声明沿用[全局语法](../../../../docs/grammar/syntax)。在参数或 `where` 子句中，`quote storage: lift *NodeStorage` 声明一个运行时依赖参数：其中 `quote` 表明该位置保留的是运行时对象的绑定身份与环境依赖，**不会**在编译期提前读取该对象未来的内存内容；`lift *NodeStorage` 标明该依赖在运行时具备的类型域。

## 正式定义

### 依赖输入与身份相等

类型所依赖的参数输入只能来自以下两种合法来源之一：

1. **编译期可计算输入**（如类型 `T: Type`、编译期常量长度 `N: usize`）；
2. **具有稳定绑定身份（runtime identity）的运行时值**（通过 `quote` + `lift` 引入）。

对于运行时依赖输入，必须严格遵守以下三条基础契约：

- **保留身份不读取未来值**：运行时对象被类型引用后，参与类型身份比较与操作环境构造，但绝不因此变成编译期已知常量数据。
- **对象有效性独立核验**：依赖对象必须在每一个实际使用它的操作点上可合法取得，并且满足资源管理层面的有效性要求（未释放、未失效、权限兼容）。**捕获或记录依赖本身不会自动延长该对象或底层内存分配的生命期。**
- **按绑定身份而非当前内容比较**：同一参数化声明的两个实例（如 `NodeIndex<a.ref>` 与 `NodeIndex<b.ref>`）是否类型相等，严格按照两个依赖参数的 identity 契约判断。即使两个运行时对象此刻所有字段的数值完全相同，也**不足以**证明它们是同一个依赖；对象移动、重赋值与失效均受资源契约约束，类型比较绝不能擅自用瞬时内存地址或当前内容值替代身份。

### 运行时依赖分配器范式与安全边界（DR-0012）

Flurry 标准库中携带 `quote .allocator: lift *A` 的容器（如 `Box`、`Vec`、`String`）是运行时依赖类型的核心范式。为保证内存安全与零开销默认全局分配器共存，该范式确立了以下三条强制边界（DR-0012）：

| 边界代号 | 规范主题 | 强制语义与安全不变量 |
|---|---|---|
| **A1** | **信任边界** | `std.mem.Allocator` 为 `pub unsafe trait`，`RawBlock.from_raw_parts` 为 `unsafe fn`；实现者必须在 `unsafe impl Allocator` 处承担返回内存块有效、独占、满足对齐要求且不小于请求布局大小的安全不变量 |
| **B1** | **批量复位边界** | 依赖 `quote .allocator` 的容器在其堆资源上隐式依赖该分配器的状态视图。长期语义下，`ArenaAllocator`、`PoolAllocator`、`ScratchAllocator`、`FixedBufferAllocator` 与 `CursorAllocator` 的 `reset` / `reset_retain` / `rewind` 通过 HO-DOSL `outcomes kill(self.alloc_state_view())` **静态拒绝**在仍有活跃容器存活期间执行复位（在该 HO-DOSL 契约接线完成前，这些批量复位方法保持 `unsafe fn` 门禁） |
| **C1** | **泄漏指针可达性** | `Box.leak(self) -> &alloc *T` 与 `Box.into_raw(self) -> &alloc *T` 必须将返回指针绑定到 `&alloc` 可达性域：当 `alloc` 为 `DefaultAllocator.default` 时，指针归属全局不可销毁区域且可写，允许自由跨作用域逃逸；当 `alloc` 为局部竞技场或栈分配器时，指针逃逸出 `alloc` 生命周期将以 **`E7306`** 静态拒绝 |

### 运行时 `quote` 实参的稳定路径要求

为了防止一个类型的依赖身份在值存活期间发生悄然漂移（从而导致创建时用的环境与方法调用或 `Drop` 清理时用的环境不一致），所有传递给运行时 `quote` 形参的实参**必须来自稳定路径（stable path）**：

| 路径形态 | 能否直接提供 `quote` 依赖身份 | 说明与正确写法 |
|---|---|---|
| 不可变 `let` 绑定 | **可以** | 名字不可重新绑定，整个作用域内身份恒定 |
| 固定全局只读来源（如 `DefaultAllocator.default`） | **可以** | 全局稳定身份，甚至可参与跨会话 `type_id` |
| 不可变依赖形参 | **可以** | 调用方已保证传入稳定身份 |
| 可证明稳定的字段或解引用投影 | **可以** | 路径上每一级都无可变重绑定 |
| 可改绑的 `var p` | **不可以** | 不能直接写成 `Ticket<p>`；若需切换环境，须先冻结快照 `let snap = p;`，再构造 `Ticket<snap>`，此后重新给 `p` 赋值不会改变已有值的环境或清理责任 |
| `var owner` 的取址 `owner.ref` | **可以**（指向固定存储位置） | 对存储位置取址与读取可变绑定拥有不同身份：`owner.ref` 在该存储位置有效期间始终指向同一对象，允许通过指针修改对象内部内容 |
| `p.ref.*`（经指针重读 `var p`） | **不可以** | `p.ref.*` 仍然是在读取 `var p` 的当前可变值，**绝不能**用它规避稳定性检查 |

### 值本体（Body）与操作环境（Environment）的分离

运行时依赖类型将值的存储与操作所需上下文解耦为两层：

- **值本体（Body）**：保存对象自身的物理数据（例如 `NodeIndex` 中仅有的一个 `u32` 字段 `index`）。
- **操作环境（Environment）**：提供解释或操作这些本体数据所需的运行时依赖对象。环境在物理上可以由多种零冗余方式承载：
  1. 位于共同的外层聚合结构体中；
  2. 在函数调用时作为编译器生成的隐藏参数传入；
  3. 直接指向合法的全局只读静态对象（如 `DefaultAllocator.default`，零本体开销、零隐藏参数开销）；
  4. 仅在必须跨越原作用域边界单独存活时，显式封闭进携带者（如闭包或环境包装结构体）。

由此带来两项核心推论：

1. **存在环境依赖不强制膨胀本体布局**：只要某个依赖只在操作时使用且可从外层共同环境取得，包含成千上万个 `NodeIndex<storage.ref>` 的数组或容器完全无需为每个元素重复存储一份 `storage` 指针。
2. **跨边界交付不可靠类型擦除作弊**：如果一个依赖型值需要返回出当前函数、存入脱离原作用域的容器或跨线程传递，必须仍然存在合法的环境变量取得方式；仅仅把类型文本中的参数抹成 `any` 或 `Any` **不会**凭空创造出所需的运行时环境。

## 常见示例

### SoA 列式存储与零指针开销的 `NodeIndex`

下面用包含三个节点的小型 SoA（Structure of Arrays）存储演示运行时依赖类型：节点数值列 `values` 与左子节点索引列 `left_indices` 分开存储，`NodeIndex` 本体仅保存一个 `u32`，而方法每次仅按需触碰对应的那一列：

~~~flurry
struct NodeStorage {
    values: Array<u32, 3>,
    left_indices: Array<u32, 3>,
}

struct NodeIndex
where quote storage: lift *NodeStorage
{
    index: u32,

    unsafe fn value(*self) -> ?u32 {
        let index = self.index.*;
        if index < 3 {
            storage.*.values[index.as(usize)]
        } else {
            null
        }
    }

    unsafe fn left(*self) -> ?Self {
        let index = self.index.*;
        if index < 3 {
            let child = storage.*.left_indices[index.as(usize)];
            if child < 3 {
                Self { index: child }
            } else {
                null
            }
        } else {
            null
        }
    }
}

test {
    let storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }
    let root = NodeIndex<storage.ref> { index: 2 }

    unsafe {
        root.value() match {
            value? => println("root value: {}", value),
            null => println("invalid root"),
        }

        root.left() match {
            child? => {
                child.value() match {
                    value? => println("left value: {}", value),
                    null => println("invalid child"),
                }
            },
            null => println("no left child"),
        }
    }
}
~~~

运行输出两行：`root value: 30` 与 `left value: 20`。观察本例的设计要点：

- 本例约定编号 `3` 表示“无左子节点”，这是应用层自己的编码约定；两个方法先做越界检查再索引数组，且 `value` 仅读取数值列、`left` 仅读取左子节点列，对缓存行高度友好。
- `NodeIndex` 的物理本体仅包含 `index: u32`；`storage` 作为运行时依赖参与类型身份与方法环境交付。`left` 返回的 `?Self` 中的 `Self` 自动保持对同一个 `storage.ref` 的依赖，绝不会退化成可用于任意存储的裸整数。
- 示例将底层存储访问封装在 `unsafe` 方法中，并在 `storage` 有效的同一作用域内调用；若将来扩大为动态列存储，存储的移动、扩容与释放有效性仍受资源契约严格约束。

### 内容相同的两个存储拥有互异的依赖身份

下面构造两个字段内容完全一致的 `NodeStorage`，观察两个索引类型如何保持严格隔离：

~~~flurry
test {
    let first_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }
    let second_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }

    let first = NodeIndex<first_storage.ref> { index: 2 }
    let second = NodeIndex<second_storage.ref> { index: 2 }

    unsafe {
        first.value() match {
            value? => println("first: {}", value),
            null => println("invalid"),
        }

        second.value() match {
            value? => println("second: {}", value),
            null => println("invalid"),
        }
    }
}
~~~

虽然两次均输出 `30`，但 `first` 的类型是 `NodeIndex<first_storage.ref>`，而 `second` 的类型是 `NodeIndex<second_storage.ref>`。

### 拒绝示例：跨存储混用索引与向 `quote` 传入可变 `var` 绑定

以下两个片段分别演示身份不匹配与不稳定路径导致的静态拒绝：

~~~flurry
-- 拒绝例 A：两个存储内容相同不产生类型相等，不可把 first 交给期望 second_storage 的位置。
fn expect_second(idx: NodeIndex<target>) -> u32
where quote target: lift *NodeStorage
{
    idx.index
}

fn bad_mix_storage(s1: *NodeStorage, s2: *NodeStorage) {
    let idx: NodeIndex<s1> = NodeIndex<s1> { index: 0 }
    let bad: NodeIndex<s2> = idx; -- 编译错误：依赖身份 s1 与 s2 不同
}

-- 拒绝例 B：可改绑的 var p 不能直接充当 quote 实参；用 p.ref.* 同样无法绕过检查。
fn bad_var_dep(a: *NodeStorage, b: *NodeStorage) {
    var current: *NodeStorage = a;
    let bad_idx = NodeIndex<current> { index: 0 } -- 编译错误：var current 不是稳定路径
    let snap = current;
    let good_idx = NodeIndex<snap> { index: 0 }   -- 合法：let snap 冻结稳定身份
    current = b; -- 重赋值 current 不影响 good_idx 已固定的依赖身份 snap
}
~~~

### 稳定路径边界：`owner.ref` 与 `p.ref.*` 的精确区别

在日常系统代码中，经常需要对一个本身内容可变的结构体（`var owner`）建立运行时依赖索引，同时又禁止对一个可重新指向其他对象的指针变量（`var p`）建立依赖。下面对比这两种写法为何结论截然相反：

~~~flurry
test {
    -- 合法：var owner 在栈上的存储位置固定不变，owner.ref 始终指向同一块 NodeStorage。
    -- 允许通过 owner.values[0] = ... 修改其内部元素，而不改变 owner.ref 的身份。
    var owner = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }
    let idx = NodeIndex<owner.ref> { index: 0 }
    owner.values[0] = 99;

    unsafe {
        idx.value() match {
            value? => println("updated value: {}", value),
            null => println("invalid"),
        }
    }
}
~~~

运行输出 `updated value: 99`。再对照不可绕过的拒绝例：

~~~flurry
-- 拒绝例：p.ref.* 依然是在读取可变绑定 var p 的当前值，不能借此绕过稳定性检查。
fn bad_deref_workaround(a: *NodeStorage) {
    var p: *NodeStorage = a;
    let illegal = NodeIndex<p.ref.*> { index: 0 } -- 编译错误：p.ref.* 读取可变绑定 p
}
~~~

### 共享外层环境 vs 逐值封闭环境布局对比

理解运行时依赖类型的零开销本质，可以对照以下三种在工程中常见的内存排布方式：

| 场景示例 | 本体布局（每元素） | 环境来源与存储成本 | 是否改变类型身份隔离 |
|---|---|---|---|
| `Array<NodeIndex<storage.ref>, 1024>` | 仅 `1024 * 4 = 4096` 字节（全为 `u32`） | 共享外层单一 `storage.ref`，零逐元素指针开销 | 否：仍严格区分 `storage.ref` 与其他存储 |
| `Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` | 仅 `(ptr, len, cap)`，零分配器字段 | 全局只读静态来源 `DefaultAllocator.default`，零本体/参数开销 | 否：且因默认分配器身份已知，错误行可消去 `AllocErr` |
| 逃逸闭包 `%{storage: *NodeStorage, idx: NodeIndex<storage>} fn() -> ?u32` | 闭包本体含 `storage` 与 `idx` | 显式封闭进闭包环境携带者，随闭包一起跨作用域存活 | 否：仍受资源与可达性生命周期契约约束 |

### 运行时依赖分配器范式（DR-0012）安全边界示意

下面的概念片段总结了 DR-0012 三条边界（A1 信任边界、B1 批量复位边界、C1 泄漏指针可达性）如何协同防止悬垂堆指针：

```text
1. [A1 信任边界]
   unsafe impl std.mem.Allocator for MyArena { ... }
   -- 分配器作者在此承担内存块有效、独占、对齐与大小的 unsafe 契约。

2. [B1 批量复位边界]
   let arena = ArenaAllocator.new(...);
   let list = Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>.new();
   -- 长期语义下 arena.reset() 通过 HO-DOSL outcomes kill(self.alloc_state_view())
   -- 静态阻止在 list 仍存活时复位竞技场（接线完成前 reset 保持 unsafe fn 门禁）。

3. [C1 泄漏指针可达性]
   -- 默认全局分配器：Box.leak(b) -> &DefaultAllocator.default *T，归属全局不可销毁区域，可自由逃逸。
   -- 局部竞技场分配器：Box.leak(local_b) -> &arena.ref *T，若返回出 arena 作用域则以 E7306 静态拒绝。
```

### 拒绝示例：依赖对象跨作用域逃逸且缺少合法环境交付

~~~flurry
-- 拒绝例：试图把依赖局部 storage 的索引返回给外层，既违反可达性又丢失有效环境。
fn bad_escape() -> Any {
    let local_storage = NodeStorage {
        values: [1, 2, 3],
        left_indices: [3, 0, 1],
    }
    -- 即使把返回描述写宽为 Any，也绝不会凭空为 local_storage 续命或制造环境
    NodeIndex<local_storage.ref> { index: 0 }
}
~~~

在边界检查阶段，编译器发现 `NodeIndex<local_storage.ref>` 的依赖对象 `local_storage` 将随函数栈帧销毁而失效，直接拒绝该逃逸，绝不因返回类型写成了 `Any` 就放松环境与资源核验。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应实践方式 | 与 Flurry 运行时依赖类型的关键差异 |
|---|---|---|
| C 句柄 + 上下文指针参数 | 每个操作手动传入 `(storage, index)` | 编译器无法静态防止把存储 A 的整数句柄误传给存储 B |
| C++ 包装类型与显式上下文 | 在句柄内部存指针或借助模板标签 | 存指针会增大本体体积；仅靠类型模板参数难以直接表达运行时动态创建对象的唯一身份 |
| Rust 泛型生命周期与幽灵类型（GhostCell / `PhantomData`） | 通过不可变生命周期品牌（generativity）编码部分归属关系 | Rust 的常量/类型泛型参数不能直接承载运行时对象身份并按环境计划自动交付给方法与 `Drop`。[Rust 泛型参数](https://doc.rust-lang.org/reference/items/generics.html) |
| Zig `comptime` 参数与显式上下文 | 运行时上下文通常通过显式结构或参数传递 | Zig 的类型参数必须是编译期已知值，不包含绑定到运行时对象身份的 `quote`/`lift` 依赖类型机制 |

## 运行时实现设计引导

为每一种涉及运行时依赖的操作建立显式的**环境取得计划（Environment Acquisition Plan）**，按以下五步降码交付：

1. **精确裁剪实际依赖**：列出该操作（方法调用、字段解释或 `Drop` 清理）在执行期确实会读取的运行时依赖集合，未使用的纯标记依赖不产生运行时代价。
2. **定位合法取得路径**：按当前上下文，从外层共同聚合、调用方的隐藏环境参数或合法的全局只读静态对象（如 `DefaultAllocator.default`）取得对应依赖指针。
3. **按需构造跨边界封闭环境**：仅当值必须逃逸出原环境作用域且调用方无法再从外部提供该依赖时，构造显式封闭携带环境。
4. **联合交付本体与环境**：将紧凑的值本体与取得的环境引用共同交付给选定操作入口。
5. **在资源检查点核验有效性**：在每次实际解引用或释放前，配合资源契约确认所依赖对象仍处于有效状态（例如竞技场未被复位、内存块未被提前销毁）。

后端优化中，同一个外层环境可以无拷贝地服务于成千上万个关联值；消除逐值冗余指针或隐藏参数传递时，**严禁**改变不同依赖身份的类型隔离，也**严禁**在值逃逸后丢失其合法环境。隐藏参数属于编译器内部调用约定，绝不自动变成用户可反射或可访问的额外结构体字段。

## 编译器实现引导

为兼顾高频类型比较的性能（interning）与运行时依赖作用域的精确性，Flurry 编译器采用**两层类型表示**：

1. **底层不可变带洞模板（Internable Holed Core）**：将类型结构中随依赖变化的位置抽象为规范洞（slot），使相同骨架的类型结构可全局 intern 共享；
2. **引用端替换表（Citation-side Substitution）**：每次引用该类型时，附带一份将各个槽位映射到具体类型、编译期值或稳定运行时依赖身份的替换表。

需要注意，模板洞**绝不是**当前类型推断里的可变元变量；共享同一个底层模板核心的两个引用，只要其替换表中的依赖身份不同，就**绝不**构成同一个语义类型。进入 IIR 阶段时，类型中的 comptime 部分已经完全求值完毕，而合法的运行时依赖则由其替换表与词法绑定环境共同解释。完整的构造、无捕获替换、比较、缓存与交付算法见[运行时依赖类型的表示](../compilation/runtime-dependent-types.md)。

前端与中端实现时需特别守住以下四项工程边界：

- **本体布局图与环境依赖图分离**：分别记录“影响本体字节布局的依赖”与“仅影响操作环境的依赖”，**严禁**把所有类型依赖盲目塞入 `sizeof` 布局依赖图（否则 `NodeIndex<storage.ref>` 的大小会虚假依赖于 `NodeStorage` 的完整布局）。
- **构建“需要依赖—可取得依赖”映射表**：在每个使用点与逃逸边界按依赖拓扑顺序合成环境取得计划；任何无法交付的依赖，诊断必须明确指出其原始声明来源以及它试图跨越的哪一个作用域边界。
- **严禁常量折叠为地址**：实例化必须保留抽象的 runtime identity，绝不能将其简化为某个具体的内存地址常量。仅当能够静态证明多个相关值绑定到同一个依赖身份时，才允许共享环境优化，绝不能仅凭形参同名合并。
- **核心验收覆盖点**：实现验收必须独立验证五项性质：（1）两个不同存储但内容相同的同值索引不可混用；（2）共享外层环境的容器不增加逐元素指针开销；（3）本体固定大小与运行时依赖共存；（4）逃逸后仍强制校验环境交付与可达性；（5）SoA 索引访问单列时不强制加载整个节点。

### 环境合成与两层类型表示交互流程

下面的逻辑步骤展示编译器如何把“带洞模板 + 引用端替换”与“环境取得计划”无缝衔接起来：

```text
Step 1: 定义端构造 InternedCore
        NodeIndexCore = StructCore { fields: [index: u32], dep_slots: [Slot(0): lift *NodeStorage] }

Step 2: 引用端附着 Substitution
        root'type = TypeRef { core: NodeIndexCore, subst: { Slot(0) -> BindingId(storage.ref) } }

Step 3: 布局查询（LayoutWorld）
        仅遍历 fields -> size_of(NodeIndex<storage.ref>) == 4 bytes, align == 4 bytes
        dep_slots 不进入 sizeof 图！

Step 4: 方法调用 root.value() 处的环境合成（Environment Synthesis）
        操作需求：{ BindingId(storage.ref) }
        当前作用域可用表：{ BindingId(storage.ref) -> LocalAddress(storage) }
        => 合成隐藏参数 env_plan = PassLocalAddr(storage)，进入安全与可达性核验

Step 5: 跨函数边界或逃逸检查
        若目标函数接收 NodeIndex<s.ref>，验证调用点 s 与实参依赖 identity 匹配；
        若试图返回依赖局部变量的索引，发现作用域外可用表缺失该 BindingId => 边界报错拒绝！
```

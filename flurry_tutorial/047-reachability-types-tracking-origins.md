# Flurry 演进手记 (047)：追踪指针从哪里来、到哪里去——可达性限定类型 &reachability_set T 入门

在 [上一篇 (046)](./046-pointer-identities-generations-and-sequential-aliasing.md) 中，我们了解了 Flurry 的指针目标身份与三维有效性模型。在同一个函数内部，编译器可以顺着每一行代码清清楚楚地追踪每个指针指向哪个局部槽位。

但是，当我们把 `RingBuffer` 拆成多个独立的函数和模块时，问题来了：
假设我们要写一个公开辅助函数 `select_longer`，它接收两个来自不同缓冲区的字符串视图 `first: str` 和 `second: str`，比较它们的长度，然后把较长的那个 `str` 返回给调用者。

如果调用者写下 `let chosen = select_longer(buf_a.as_str(), buf_b.as_str());`：

由于 Flurry 采用模块化契约检查——**对 `pub fn`、`case def` 和 `trait` 接口，编译器不做基于函数体的自动推导，只看函数签名本身**（而包内私有函数与局部闭包则可直接从函数体自动推导返回依赖）。
那么，仅仅看着 `pub fn select_longer(first: str, second: str) -> str` 这个签名，不写 `&...` 限定意味着接口承诺返回值**不依赖任何输入参数视图**；一旦函数体实际返回了 `first` 或 `second`，编译器就会直接拒绝并提示你补全可达性限定！

在 C/C++ 中，函数签名对这件事完全是个哑巴，全靠人类自己读文档猜；
在 Rust 中，你需要在类型里塞进一套专门的生命周期撇号语法 `fn select_longer<'a>(first: &'a str, second: &'a str) -> &'a str`。但当结构体里既有所有权对象又有多个不同来源的指针时，Rust 的 `'a, 'b, 'c` 很快就会在整棵类型树上传染蔓延。

Flurry 用一套更直接、更正交的机制解决了这个问题：**可达性限定类型（Reachability-Qualified Type）`&r T`**（详见 `docs/resource-management/reachability.md` 与 `docs/grammar/index.md`）——直接引用具体的 `MemoryView`（经 `AsCell` 自动规约），完全无需声明无意义的生命周期泛型变量名！

---

## 一、 别认错人为什么类型前面的 `&` 并非“取地址”？

在正式认识 `&r T` 之前，我们先消除一个 C/Rust 程序员最容易产生的视觉误会。

还记得我们在第一卷反复强调过的 Flurry 语法核心原则吗？
- **在普通值表达式中，偏爱后缀**：取地址一律写 **`expr.ref`**，解引用一律写 **`expr.*`**。在值表达式里，根本没有前缀 `&x` 这种写法。
- **在类型表达式中，偏爱前缀**：我们在前面已经见过了三种前缀修饰类型，今天我们将迎来第四位家族成员：

```text
  Flurry 的前缀限定类型家族（详见 `docs/grammar/index.md`）：
  ┌──────────────────────────┬────────────────────────────────────────────────┐
  │ 1. `?T`                  │ 可选类型 (Option Type)                         │
  │ 2. `!Errors T`           │ 错误限定类型 (Error-Qualified Type)            │
  │ 3. `#Effects T`          │ 效应限定类型 (Effect-Qualified Type)           │
  │ 4. `*T`                  │ 指针类型 (Pointer Type)                        │
  │ 5. `&reachability_set T` │ 可达性限定类型 (Reachability-Qualified Type)   │
  └──────────────────────────┴────────────────────────────────────────────────┘
```

看清楚了吗？
当你看到 **`&r T`** 时，它**并非**“指向 `T` 的引用”（指针永远是 `*T`），而是给类型 `T` 挂上了一个**可达性限定前缀 `&r`**：
> **`&r T` 的含义是：这个类型为 `T` 的值（无论是指针 `*u8`、切片视图 `str`，还是内部藏着指针的结构体 `BufferView`），在使用时要求可达性集合 `r` 中的外部资源及相关事实保持存活有效。**

注意两条重要的边界规则（详见 `docs/resource-management/reachability.md`）：
1. **限定本身只声明“依赖要求”，不延长目标寿命**：给类型写上 `&r T` 是向调用者坦白“我依赖 `r` 所指向的 `MemoryView`”，它不会替你把即将销毁的对象留在内存里，也不会自动授予对 `r` 的写入或释放许可。
2. **`T` 可以是任何含视图的类型**：哪怕 `T` 是一个深层嵌套的用户自定义结构体 `PacketView`，只要里面包含了指向外部资源的指针，你都可以在最外层直接用 `&r PacketView` 来描述它的外部依赖，而无须像在 Rust 里那样把 `'a` 侵入式地写进每一层结构体泛型参数里。

---

## 二、 跨公开接口边界的依赖追踪——`&first &second str` 与 `&(first, second) str`

现在，让我们按照 `docs/resource-management/reachability.md` 的正式语法写出 `longest` 函数的公开签名：

```flurry
use std.prelude.*;

-- 接受：first、second 经 str 的 AsCell 规约到各自字符缓冲区，无需声明额外泛型变量。
-- 多个限定可串联写作 `&first &second str`，也可分组简写为 `&(first, second) str`。
pub fn longest(first: str, second: str) -> &first &second str {
    if first.len() >= second.len() {
        first
    } else {
        second
    }
}
```

停下来，仔细端详这个极其清爽的签名：
1. **无需声明无意义的生命周期泛型变量**：在 `&r T` 的规格上下文中，`r` 的目标类型为 `builtin.MemoryView`，按 `AsCell` 规则自动规约（`str` 的 `AsCell` 指向其背后的字符缓冲区），直接写参数名即可，完全不需要写 `where r1: Type.vars.ReachSet, r2: Type.vars.ReachSet` 之类的样板！
2. **返回类型 `-> &first &second str`（等价于 `-> &(first, second) str`）**：多个 `&r` 前缀串联或分组时，均表示**合并（取并集）它们的区域依赖要求**。注意 `first.len()` 与 `second.len()` 仅读取局部描述符槽，不访问外部字符缓冲区，因此也不需要额外写内存读取足迹。
3. **可见性边界清晰**：
   - 包内私有函数与局部闭包可以直接省略 `&...`，编译器从函数体自动推导精确依赖；
   - `pub fn`、`case def`、`trait` 接口**绝不自动省略**（包括**不引入**“单输入参数默认补 `&self`”的隐式规则——因为对于 `String.as_str(*self)`，隐式补成 `&self` 会把依赖误绑到描述符槽位 `self'refcell` 而非堆缓冲区 `self.buffer()`，显式写 `-> &self.buffer() str` 简短且绝无歧义）。

下面来看看当调用者调用 `longest` 时，编译器是怎么利用 `&first &second str` 查账的：

```text
  调用端环境：
  let buf_a = String.from_str("ring_buffer_alpha")!;  ──► 堆缓冲区: Alloc_A
  let buf_b = String.from_str("beta")!;               ──► 堆缓冲区: Alloc_B

  调用：
  let result = longest(buf_a.as_str(), buf_b.as_str());
                       ──────────────  ──────────────
                         first = Alloc_A  second = Alloc_B
                                │              │
                                └──────┬───────┘
                                       ▼
                        返回值 `result` 的类型获得限定：
                        `&{Alloc_A} &{Alloc_B} str`
                        (即：只要还会使用 `result`，`Alloc_A` 和 `Alloc_B` 都必须保持有效。)
```

> **💡 核心心智模型：为什么 `&first &second str` 是“要求的上界”而非“同时指向两块内存”？**
> 也许你会问：“在运行时，`longest` 明明只返回了 `first` **或者** `second` 其中的一个，怎么会变成 `&first &second str` 呢？”
> 这正是静态类型系统**保守上界（Conservative Upper Bound）**的智慧：
> - 因为在编译期，编译器不展开 `pub fn` 的函数体、也无从得知运行时 `first.len() >= second.len()` 究竟是真是假，所以为了保证内存安全与 SemVer 稳定，公开签名用 `first` 和 `second` 的**并集**作为返回值依赖的上界；
> - 它**并非声称**返回的那个 `str` 指针同时劈叉指向了两块字符内存，而是告诉调用者：“为了安全使用这个返回值，请确保 `first` 的来源和 `second` 的来源此刻都还活着。”
> - 同时，编译器规定：函数的实际依赖要求可以向更大的保守上界扩展（比如只返回 `first` 的函数也可以声明返回 `&first &second str`），但**禁止在没有依据的情况下删掉实际仍然需要的来源**。

来看看如果调用者在拿到 `result` 之后、使用 `result` 之前，偶有疏忽把其中一个来源 `buf_b` 给改坏（扩容重分配）或移走了，编译器会怎么拦截：

```flurry
-- ❌ 编译期直接报错（设计契约：buf_b.push_str 可能终结旧字符分配，违反 result 的可达性要求）。
use std.prelude.*;

pub fn longest(first: str, second: str) -> &first &second str {
    if first.len() >= second.len() {
        first
    } else {
        second
    }
}

fn broken_caller() -> !std.mem.AllocErr void {
    let buf_a = String.from_str("ring_buffer_alpha")!;
    let buf_b = String.from_str("beta")!;

    -- result 携带了 &{buf_a.buffer()} &{buf_b.buffer()} 的可达性要求
    let result = longest(buf_a.as_str(), buf_b.as_str());

    -- 破坏了 buf_b 的字符分配世代。
    buf_b.push_str("_reallocated_and_invalidated")!;

    -- 错误：使用 result 要求 buf_a 和 buf_b 的原字符分配均保持有效，
    -- 但 buf_b 的原分配已在上一行失效。
    println("{}", result);
}
```

而在正确保持两个来源存活的代码中，调用则畅通无阻：

```flurry
use std.prelude.*;

pub fn longest(first: str, second: str) -> &first &second str {
    if first.len() >= second.len() {
        first
    } else {
        second
    }
}

fn valid_caller() -> !std.mem.AllocErr void {
    let buf_a = String.from_str("ring_buffer_alpha")!;
    let buf_b = String.from_str("beta")!;

    let result = longest(buf_a.as_str(), buf_b.as_str());
    println("longest is: {}", result);
}
```

> **💡 两类依赖强度：`Alive` 与 `LayoutStable`**
> 依赖图中的每条可达性边还区分两种有效性强度：
> - **`Alive`**：普通存储槽位与当前世代保持存活（如普通标量 `var x = 42i32` 覆写 `x = 99i32` 仅撤销内容事实，不破坏 `x.ref` 的 `Alive` 资格）；
> - **`LayoutStable`**：除了存活外，外层结构/标签布局未被整体覆写——例如从 `enum Value` 解构出内部变体载荷指针 `p: *i32` 后，整体覆写 `v = Value.text(...)` 会产生 `write(v'cell)`，直接使依赖 `LayoutStable` 的 `p` 失效！

---

## 三、 分清“自身拥有的内部资源”与“指向外部的可达依赖”

在设计 `RingBuffer` 容器时，有一个尤为重要的问题必须厘清：
**为什么 `String` 或 `Vec<i32>` 内部明明也有指向堆内存的指针，但它们的返回类型却无需写 `&r String` 或 `&r Vec<i32>`？而一旦变成 `Vec<*i32>`，就又需要追踪外部可达依赖了？**

下面把**“自身拥有的内部资源（Owned Internal Resource）”**和**“外部可达性要求（External Reachability Requirement）”**放在显微镜下对比（详见 `docs/resource-management/reachability.md`）：

```text
  情况 A：`Vec<i32>` 或 `String`（纯拥有者 Owner）
  ┌──────────────────┐         ┌─────────────────┐
  │ Vec<i32> 描述符  │ ──拥有─►│ [ 10, 20, 30 ]  │ (堆缓冲区归 Vec 自己全权管理。)
  └──────────────────┘         └─────────────────┘
  ──► 当 `Vec<i32>` 按值移交时，堆缓冲区的寿命跟着 `Vec<i32>` 一起走，
      独立于任何外部局部变量的存活。因此它没有外部 `&r` 要求。

  情况 B：`Vec<*i32>`（拥有元素缓冲区的指针容器）
  ┌──────────────────┐         ┌─────────────────┐         ┌──────────────────┐
  │ Vec<*i32> 描述符 │ ──拥有─►│ [ ptr1, ptr2 ]  │ ──指向─►│ 外部变量 `local` │
  └──────────────────┘         └─────────────────┘         └──────────────────┘
     (这层堆内存归 Vec 管)         (但里面装的指针元素，依然依赖外部的 `local`。)
```

看明白这层精妙的边界了吗？
1. **`Vec<*i32>` 自己拥有的那块元素数组堆内存**，属于它自己的内部资源，可以随着 `Vec` 的按值返回安全移交；
2. 但是，**数组里面装的每一个 `*i32` 指针元素所指向的外部目标**，并未归 `Vec` 拥有。因此，`Vec<*i32>` 依然必须诚实地暴露它内部元素对外部目标的可达性要求。

### 顺便认识一下：六大粗粒度来源根（Origin Roots）

在阅读编译器的诊断信息或编写高级底层契约时，你还会见到 Flurry 定义的六个内置粗粒度**来源根（Origin Roots）**：
- **`.constant`**：编译期/只读常量区；
- **`.heap`**：动态堆分配区；
- **`.local`**：函数栈帧局部存储区；
- **`.global`**：全局静态存储区；
- **`.tls`**：线程局部存储区（Thread-Local Storage）；
- **`.external`**：外部 FFI 或硬件映射区。

但请千万记住 Flurry 的安全红线（详见 `docs/resource-management/reachability.md`）：
**来源根只表示粗粒度的来源类别，有别于“同属一个类别的对象就永远有效”。**
- 属于 `.heap` 的对象，一旦 `free` 或扩容，它的世代照样终结；
- 属于 `.local` 的对象，每次函数调用都有自己独立的栈帧生命周期——编译器**绝不会将不同函数调用的局部存储合并成一个全程序长生不老的 `.local` 对象**。

---

## 本篇小结

在这一篇里，我们正式掌握了 Flurry 跨函数追踪指针与视图来源的利器——可达性限定类型 `&r T`：

| 核心概念 | 语法 / 表示 | 关键语义规则 |
| :--- | :--- | :--- |
| **可达性限定类型** | `&r T` | 前缀类型修饰（非取址运算）；`r` 经 `AsCell` 规约为 `MemoryView`，表示使用 `T` 时要求其资源有效 |
| **多来源并集上界** | `&a &b T` / `&(a, b) T` | 保守合并多个可能来源的可达性要求；只声明依赖，不自动延长目标寿命或授予写权限 |
| **可见性与推导边界** | 私有函数 vs `pub fn` | 包内私有函数与局部闭包自动推导返回依赖；`pub fn`/`case def`/`trait` 须在签名中显式声明 |
| **内部拥有 vs 外部要求** | `Vec<i32>` vs `Vec<*i32>` | 容器自身管理的堆分配随移动转交；但容器内指针元素指向的外部对象依赖仍须暴露 |
| **粗粒度来源根** | `.local`, `.heap`, `.constant` 等 | 仅标识存储类别；不同调用的 `.local` 栈帧严格隔离，绝不合并为永久有效 |

### 下一篇预告

现在我们已经认识了 `&r T`，也知道了 `Vec<*i32>` 会保留元素指向外部目标的可达依赖。
在真实的工程代码里，总有一些“手巧”的程序员试图通过各种花式手段，把一个指向局部变量 `let local = 23i32;` 的指针偷偷带出函数作用域（即**悬垂指针逃逸，Dangling Escape**）：
- **手段一**：直接 `return local.ref;`；
- **手段二（暗度陈仓）**：创建一个堆容器 `let values = Vec.new();`，执行 `values.push(local.ref);`，然后把 `values` 返回出去——心想：“`Vec` 是在堆上的，我把指针塞进堆里带出去，编译器总管不着了吧？”
- **手段三（偷梁换柱）**：把 `local.ref` 塞进一个闭包或者擦除类型的动态接口里返回出去；
- **手段四（金蝉脱壳）**：先让 `var saved = local.ref;`，然后在返回前用外部传入的参数 `saved = outer;` 覆盖它——哪种覆盖能安全过关，哪种在分支里的半吊子覆盖又会被编译器精准识破？

在下一篇 **《Flurry 演进手记 (048)：阻止悬垂指针逃逸出作用域——返回值、容器与闭包中的可达性检查》** 中，我们将上演一场精彩的“指针越狱与编译器缉捕”实战演练。

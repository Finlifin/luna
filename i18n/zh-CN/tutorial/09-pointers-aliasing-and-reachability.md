# 09. 指针、顺序别名与可达性追踪

**语言：** [English](../../../tutorial/09-pointers-aliasing-and-reachability.md) · 简体中文

当代码只需原地读取或更新已有存储时，没有必要在每次调用时都移动或克隆整个值。Flurry 提供统一的运行时指针类型 `*T`，具备机器字宽布局、默认允许顺序别名，并通过静态可达性追踪拦截悬垂逃逸，而无需引入抽象生命周期类型参数。

本章讲解取地址（`.ref`）、解引用（`.*`）、指针字段投影、为什么 `let` 不会冻结字段或所指对象、顺序别名规则，以及可达性限定符（`&origin T`）。

## 取地址、解引用与字段投影

Flurry 使用后缀 `.ref` 获取可寻址存储位置的地址，使用后缀 `.*` 解引用指针：

```flurry
use std.prelude.*;

struct Counter {
    label: str,
    value: u32,

    fn bump(*self, delta: u32) {
        self.value.* += delta;
    }

    fn current(*self) -> u32 {
        self.value.*
    }
}

test ref_deref_and_field_projection {
    let counter = Counter { label: "hits", value: 10u32 }
    let ptr: *Counter = counter.ref;
    let field_ptr: *u32 = ptr.value;
    field_ptr.* = 15u32;
    ptr.bump(5u32);
    println("{}: {}", counter.label, counter.current()); -- 输出：hits: 20
}
```

请留意 `ptr.value` 和 `self.value.*` 体现的核心规则：

- **通过指针投影字段直接得到字段指针**：当 `ptr` 类型为 `*Counter` 时，`ptr.value` 的类型已经是 `*u32`（不要写 `ptr.value.ref`）。
- **显式解引用读写字段**：`ptr.value.*` 读取 `u32` 值，`ptr.value.* = 15u32;` 原地修改字段，不会复制 `Counter`。
- **目标类型引导的 `Copy` 读取**：当字段指针出现在明确期望具体 `Copy` 值类型的位置（例如 `let n: u32 = ptr.value;` 或带具体值返回类型的返回位置）时，编译器会自动插入受检的 `.*` 读取；若没有明确的值目标类型，`let f = ptr.value;` 会保留 `*u32` 指针类型。

普通指针 `*T` 实现 `Copy`，宽度与 `usize` 相同，且不展开 `T` 的完整按值布局，因此可以直接在递归结构体（例如保存 `?*Node` 的链表节点）中使用。指针**仅存在于运行时**；编译期（`comptime`）代码没有指针，而是采用值引用 `self` 语义（见[第 21 章](21-compile-time-computation-and-staging.md)）。

## 为什么 `let` 不会冻结字段或所指对象

在上面的示例中，`counter` 是用 `let` 绑定的，但 `field_ptr.* = 15u32;` 与 `ptr.bump(5u32)` 依然可以修改 `counter.value`。这是 Flurry 的明确设计：

- **`let` 仅禁止对该标识符执行整体重绑定**（在 `let` 绑定上写 `counter = Counter { ... };` 或 `count += 1;` 会被拒绝）。
- **`var` 允许对该标识符执行整体重绑定。**
- **底层存储是否可写取决于对象的存储类别与内存契约**，而不取决于局部变量是用 `let` 还是 `var` 声明的。

```flurry
use std.prelude.*;

struct Cell {
    value: u32,
}

derive Sync for Cell;

static READ_ONLY_CELL: Cell = Cell { value: 42u32 }

test let_vs_static_mutability {
    let cell = Cell { value: 1u32 }
    cell.value = 2u32; -- 允许：局部栈存储本身可写。
    let p = cell.ref;
    p.* = Cell { value: 3u32 } -- 允许通过指针写入。

    -- 编译期错误：`cell` 是 `let` 绑定，不能直接重绑定。
    -- cell = Cell { value: 4u32 }

    let ro = READ_ONLY_CELL.ref;
    println("{}", ro.value.*); -- 允许：读取不可变 `static` 是安全的。
    -- 编译期错误：`READ_ONLY_CELL.ref` 仅具有 `.read_only` 权限。
    -- ro.value.* = 99u32;
}
```

不可变 `static` 声明在 `safe` 代码中携带 `.read_only` 权限；而局部 `let` 绑定占用的是可写栈存储，只是不允许把变量名本身整体改绑到另一个值。

## 顺序别名与指针有效性

Flurry 允许顺序代码中的多个 `*T` 指针指向同一块存储。普通 `*T` **不带**隐式的独占别名假设：

```flurry
use std.prelude.*;

fn write_then_read(first: *i32, second: *i32) -> i32 {
    first.* = 11i32;
    second.*
}

test sequential_aliasing {
    var number = 3i32;
    let result = write_then_read(number.ref, number.ref);
    println("{}", result); -- 输出：11
}
```

由于 `first` 与 `second` 可能指向同一个 `i32`，执行 `first.* = 11i32` 会直接改变 `second.*` 观察到的内容，同时作废先前关于 `second.*` 的内容事实（例如此前的判断 `second.* < 5`）。如果算法或优化需要确保两个指针互不重叠，则通过[第 10 章](10-memory-views-and-outcomes.md)介绍的 `MemoryView` 契约显式声明分离性。

### 过期指针句柄与非法解引用

复制一个指针（`let b = a;`）复制的是地址句柄，并让 `b` 直接关联到**目标存储**本身，而非关联到 `a` 所在的局部栈槽。只要底层目标仍存活，离开 `a` 的作用域后 `b` 依然有效。

同时，Flurry 明确区分**持有已过期的指针位模式**与**解引用已失效目标**：

```flurry
use std.prelude.*;

test stale_handle_vs_dereference {
    var saved: ?*i32 = null;
    do {
        let temp = 42i32;
        saved = temp.ref;
        if saved is ptr? do {
            println("inside: {}", ptr.*); -- 合法：`temp` 此时仍存活。
        }
    }
    -- `temp` 已清理。让 `saved` 正常丢弃是允许的，
    -- 因为丢弃 `?*i32` 不会解引用这个过期地址。
    -- 取消下面这行注释将触发编译期错误：
    -- if saved is ptr? do { println("{}", ptr.*); }
}
```

如果向一个唯一确定的局部指针槽（`var saved`）覆写新的有效指针（`saved = outer;`），编译器会执行**强更新（strong update）**，用 `outer` 的依赖替换掉原先的过期依赖。而通过可能存在歧义的别名写入时（例如可能指向两个槽位之一的 `**i32`），编译器保守地执行**弱更新（weak update）**，保留先前依赖。

对 `enum` 值执行整体覆写（`v = Value.other(...)`）同样会使先前指向解构变体载荷的指针失效，因为原变体的布局稳定性已不再成立。

## 可达性限定符（`&origin T`）

Flurry 不使用抽象生命周期类型参数（如 `'a`、`'b`），而是用前缀可达性限定符 `&origin T` 直接声明返回指针或视图所依赖的底层存储区域。

### 私有推导与公开签名

在包内私有函数（`fn`）与局部闭包中，编译器会根据函数体自动推导返回依赖。而在**公开函数（`pub fn`）**、`trait` 方法以及动态分派接口上，签名必须显式写出依赖契约，避免调用方耦合到私有实现细节：

```flurry
use std.prelude.*;

-- 编译期错误：`pub fn` 返回借用视图时不能省略 `&...`
-- pub fn longer_missing(a: str, b: str) -> str {
--     if a.len() > b.len() { a } else { b }
-- }

-- 合法：返回的 `str` 可能依赖于 `a` 或 `b` 的底层缓冲区。
pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() { a } else { b }
}

-- 等价的分组写法：
pub fn shorter(a: str, b: str) -> &(a, b) str {
    if a.len() < b.len() { a } else { b }
}
```

`&a &b T` 与 `&(a, b) T` 语义完全等价：使用返回的 `T` 时，要求支撑 `a` 与 `b` 的存储仍然有效。可达性限定符严格属于**义务约束**而非权限授予——它不会延长 `a` 的生命周期，不会冻结 `a`，也不会授予写入或释放权限。

### 跨作用域与跨容器拦截悬垂逃逸

函数退出时，Flurry 会先执行全部局部变量的 `Drop` 清理，**随后**校验返回值携带的每条依赖是否仍指向存活存储：

```flurry
use std.prelude.*;

-- 编译期错误：`local` 在函数退出时清理，导致 `local.ref` 失效。
-- fn escape_local() -> *i32 {
--     let local = 23i32;
--     local.ref
-- }

-- 编译期错误：堆容器无法“洗白”指向栈局部变量的依赖。
-- fn escape_via_vec() -> Vec<*i32> {
--     let ptrs: Vec<*i32> = Vec.new();
--     let local = 23i32;
--     ptrs.push(local.ref);
--     ptrs
-- }
```

同一套追踪机制也能捕获堆容器的缓冲区失效问题。当 `String.as_str(*self)` 返回 `&self.buffer() str` 时，视图绑定的是字符串的**堆字符缓冲区**，而不是 `String` 描述符变量本身：

- 把 `String` 移动到结构体或另一个绑定中时，堆缓冲区原址保持存活，因此 `str` 视图在移动后依然有效（只要 `String` 本身没有被清理或重分配）。
- 调用 `text.push_str(" more")` 可能触发重分配并释放旧缓冲区，因此在 `push_str` 之后继续读取此前取得的 `str` 会在编译期被拦截：

```flurry
use std.prelude.*;

fn read_after_append() {
    let text = String.from_str("hello");
    let old_view = text.as_str();
    text.push_str(" world");
    -- 编译期错误：`push_str` 可能重分配 `text.buffer()`，使 `old_view` 失效。
    -- println("{}", old_view);
    let fresh_view = text.as_str();
    println("{}", fresh_view);
}
```

### 容器视图与元素来源

在 `String.as_str(*self) -> &self.buffer() str` 中，`self.buffer()` 是一个具名 `spec fn` 内存视图，用来区分堆缓冲区与描述符槽位 `self`。相比之下，按值取出元素的泛型方法（例如 `Vec<T>.get(*self, i: usize) -> ?T`）传播的是元素*内部*携带的外部依赖，而非绑定到 `Vec` 自身的堆缓冲区。因此，对 `Vec<str>` 扩容不会误伤已经从中取出的 `str`，但修改真正持有字符数据的底层 `String` 仍会被静态捕获。

## 小结

- 使用 `.ref` 取地址（`*T`）、`.*` 解引用；通过指针投影字段（`p.field`）直接产出字段指针（`*FieldType`）。
- `let` 只禁止整体重绑定标识符，不禁止修改字段或通过 `.ref` 写入；只读约束来自内存契约或不可变 `static`（`.read_only`）。
- 顺序代码中默认允许 `*T` 指针别名；通过别名写入会同步更新共享存储，并作废过时的内容事实。
- 持有或平凡丢弃过期的 `*T` 句柄是合法的，但解引用失效目标或返回指向已销毁局部存储的指针会在编译期被拒绝。
- 返回借用指针或视图的公开函数使用 `&origin T`、`&a &b T` 或 `&(a, b) T` 标注来源依赖；堆容器不会掩盖栈局部依赖。

---

**上一章：** [08. 仿射值、Copy / Clone 与确定性清理](08-affine-values-copy-clone-and-drop.md) · **目录：** [教程首页](README.md) · **下一章：** [10. 内存视图与 outcomes 行为契约](10-memory-views-and-outcomes.md)

**权威参考：**
- [指针与访问](../docs/resource-management/pointers.md)
- [绑定与赋值](../docs/resource-management/bindings.md)
- [可达依赖与有效性](../docs/resource-management/reachability.md)

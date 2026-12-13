# 类型、分配器、可达性与内存契约设计手册

本手册沉淀 `library/std`、`library/builtin`、`packages/json_kit`、`packages/slot_map`、`tmp/silver_term` 与 `docs/resource-management/` 中经验证的接口签名模板。

---

## 1. 运行时依赖 Allocator 与零 `AllocErr` 范式

### 1.1 分配型容器的标准签名模板

```flurry
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}

pub struct Buffer
where
    T: Type,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    raw_addr: usize,
    raw_len: usize,
    raw_cap: usize,
}

impl Drop for Buffer<T, .A = A, .allocator = alloc>
where
    T: Type,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    fn drop(*self) {
        -- 释放逻辑直接使用环境中的 `alloc`，容器本体不占额外的 allocator 指针字段
        ...
    }
}
```

关键收益：
1. 使用默认全局分配器（`Buffer<u8>`）时容器本体为 24 字节，零额外存储开销。
2. 不同局部 `ArenaAllocator` 实例（`Buffer<u8, .A = ArenaAllocator, .allocator = a1.ref>` vs `a2.ref`）类型不同，编译期杜绝跨分配器混放或误释。
3. 始终使用 `DefaultAllocator.default`（类型为 `*SystemAllocator`），严禁导出或引用 `GLOBAL`。

### 1.2 双轨可失败构造/操作接口（`try_*` + `!DecideAllocErr(alloc)`）

纯分配操作（无额外领域错误）推荐用「私有/公开 `try_*` 返回 `!AllocErr` + 主入口一行 `deliver_alloc<alloc>`」模式，彻底消灭重复 `inline if Id<alloc>` 模板：

```flurry
impl Buffer<T, .A = A, .allocator = alloc>
where
    T: Type,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub pure fn new() -> Self {
        Buffer<T, .A = A, .allocator = alloc> {
            raw_addr: 0usize,
            raw_len: 0usize,
            raw_cap: 0usize,
        }
    }

    pub fn try_with_capacity(cap: usize) -> !AllocErr Self {
        ...
    }

    pub fn with_capacity(cap: usize) -> !DecideAllocErr(alloc) Self {
        deliver_alloc<alloc>(Self.try_with_capacity(cap))
    }
}
```

### 1.3 同时含分配错误与领域错误的接口

直接组合前缀错误行：`-> !DecideAllocErr(allocator) !CodecErr ResultType`：
- 当 `Id<allocator> == Id<DefaultAllocator.default>`：`![] !CodecErr R` 归约为 `!CodecErr R`（默认分配器 OOM 中止，调用方零 `AllocErr` 噪声）。
- 当传入自定义 `ArenaAllocator` / `FixedBufferAllocator` / `static` 分配器：`![AllocErr] !CodecErr R` 归约为 `![AllocErr, CodecErr] R`，调用方可精确捕获或用 `.use(oom_handler)` 恢复。

推荐在包的 `errors.fl` 中沉淀一个通用的 `deliver_domain_alloc` 辅助函数（源自 `packages/yaml_kit/src/errors.fl`），让所有带领域错误的公开入口一行复用，彻底消除重复的 `inline if Id<allocator>` 分支：

```flurry
pub fn deliver_domain_alloc(
    comptime D: Type,
    result: ![AllocErr, D] T,
) -> !DecideAllocErr(allocator) !D T
where
    quote allocator: lift Type.vars.Any,
    T: Type,
{
    inline if Id<allocator> == Id<DefaultAllocator.default> {
        result! {
            AllocErr.OutOfMemory => builtin.control.runtime_abort(),
            AllocErr.InvalidLayout => builtin.control.runtime_abort(),
        }
    } else {
        result
    }
}
```

### 1.4 跨分配器与缓冲区复用（`*_into`）

```flurry
pub fn encode_into(
    value: *T,
    out: *Vec<u8, .A = OA, .allocator = oa>,
) -> !DecideAllocErr(oa) !EncodeErr void
where
    T: Type,
    requires T :- Encode,
    OA: Type,
    requires OA :- Allocator,
    quote oa: lift *OA,
{
    ...
}
```

- 写入外部调用方容器时，参数化调用方自己的 `OA` / `oa`，不强迫与 `self` 同一个分配器。
- 涉及堆输出的编解码器/格式化器，总是成对提供 `to_xxx_into(..., out: *Vec<u8, ...>)` 与便捷 `to_xxx_string(...)`。

---

## 2. 可达性 `&r T`、`AsCell` 与 `spec fn` 视图设计

### 2.1 `AsCell` vs 具名 `spec fn` 视图的清晰分工

| 类型类别 | 是否实现 `AsCell` | 理由与用法 |
|---|---|---|
| 指针与轻量视图（`*T`、`str`、`Slice<T>`、`NonNull<T>`、`JsonScanner`、`MutexGuard<T>`） | **实现 `AsCell`** | 该值本身不拥有堆分配，只指向外部目标；在 `&view T` 或 `read(view)` 中直接规约到其目标 `MemoryView` |
| 拥有型堆容器（`Box`、`Vec`、`String`、`CowStr`、`HashMap`、`JsonDoc`） | **不实现 `AsCell`** | 必须严格区分「容器描述符槽（`self'refcell`）」与「堆缓冲区（`self.buffer()`）」；移动容器描述符不会 `kill` 堆分配，因此借出视图应绑到 `&self.buffer()` 而非 `&self` |

```flurry
-- 视图类型：实现 AsCell，让 &scanner 直接指向源输入区间
impl AsCell for JsonScanner {
    spec fn as_cell(self) -> MemoryView {
        self.input
    }
}

-- 拥有型容器：暴露具名 spec fn 视图，借出方法精准标注 &self.buffer()
impl CowStr<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn buffer(*self) -> MemoryView {
        ptr_from_addr<u8>(self.raw_addr.*)'refcell
    }

    pub fn as_str(*self) -> &self.buffer() str {
        ...
    }
}
```

### 2.2 公开接口 `&r T` 规则速记

1. **`pub fn` / `case` / `trait` 方法不做函数体推导**：
   - 未写 `&...` 意味着承诺返回不借用任何输入存储；若实际返回输入借用视图会触发 `[E7304]`。
   - 多来源借用写 `&a &b str` 或 `&(a, b) str`。
   - 协议泛型方法通过关联 `spec fn` 视图传递精确来源：
     ```flurry
     pub trait Index where Idx {
         assoc Output: Type;
         spec fn index_view(*self) -> MemoryView { self'refcell }
         fn index(*self, idx: Idx) -> &Self.as(Index<Idx>).index_view(self) *Output;
     }
     ```
2. **参数多态元素溯源**：泛型非指针返回如 `pub fn get(*self, i: usize) -> ?T` 或 `unwrap_or(self, fallback: T) -> T` 在不写 `&...` 时，编译器自动传递携带 `T` 的元素内部 provenance（不会误绑到容器 `self.buffer()`），标量实例化时零开销。若只需其中某个参数（如 `first_only(a: T, b: T) -> &a T`），显式写出以收紧上界。
3. **禁止用裸 `usize` 绕过可达性**：若结构内部以 `usize` 持有借用地址（如零拷贝 DOM），必须保留对应 `MemoryView` / `&input` 契约，否则调用方无法获得悬垂检测保护。

---

## 3. 内存效果 `outcomes` 与运行时纯度（P0–P5）

- **何时标 `pure fn`**：凡结果仅依赖显式输入值语义与常量、不修改外部状态、不产生新可观察资源身份（允许内部私有 `var` 与局部指针），一律标 `pure fn`（P4），为调用方默认参数、优化与推理提供静态依据。
- **何时显式写 `outcomes`**：对核心数据结构与分配器原语，用 `read`/`write`/`kill`/`move`/`connect`/`system`/`modify` 描述精确足迹；涉及容量快慢路径时用条件分支 `outcomes`：
  ```flurry
  where outcomes
      case:within_cap self.length() < self.cap() =>
          modify(self) and write(self.at_view(self.length())),
      case:need_realloc else =>
          modify(self, A.as(Allocator).alloc_state_view(alloc))
              and read(.heap) and write(.heap) and kill(self.buffer()) and kill(.heap) and system(),
  ```
- **注意枚举整体覆写语义**：对 `*Enum` 执行整体覆写触发 `write(v'cell)`，会使此前解构出的载荷指针（`LayoutStable`）全部失效。需要长期持有的变体句柄应使用索引或独立存储。

---

## 4. `Linear` 精确一次义务类型与 `OptionCase` 零开销空值

### 4.1 何时用 `impl Linear`

当「忘记调用收尾方法」或「重复提交一次操作」会导致**协议损坏、安全漏洞或资源/账本失衡**时，使用 `impl Linear`：
- 一次性加密 Nonce 凭证（`NonceTicket`）——杜绝 AEAD nonce 重用与泄露。
- 必须发终止帧的流式编码器（`ChunkedWriter`）——强制调用 `.finish()` 或显式 `.abort()`。
- 配对事务/追踪令牌（`SpanToken`、`TxGuard`）——强制显式提交或回滚。

**设计边界**：
- `Linear` 与 `Once`、`Drop`、`Copy`、`Clone` 互斥；普通泛型 `where T` 默认约束为仿射，接受 `Linear` 按值输入的泛型必须显式写 `where T :- Linear`。
- **`Linear` 不可作为 `async effect` / `AsyncHandle<T>` 的返回值**（异步句柄需要可取消 `Drop`）。

### 4.2 何时用 `impl OptionCase`

凡存在天然无效位型的值类型（非零指针 `c.Ptr<T>` / `NonNull<T>`、POSIX fd `-1i32`、32 位密集句柄 `u32.MAX`），一律实现 `OptionCase`：

```flurry
pub struct PtyFd {
    raw: i32,
}

derive Clone, Copy, Eq, Debug for PtyFd;

impl OptionCase for PtyFd {
    fn option_case_is_some(*self) -> bool = self.raw.* >= 0i32;
    unsafe fn option_case_null() -> Self = PtyFd { raw: -1i32 }
}
```

并在单元测试中用 `assert_eq(Type.size_of(?PtyFd), Type.size_of(PtyFd));` 钉死零 tag 布局契约。

---

## 5. 一般运行时依赖类型（`quote .ctx: lift *Ctx`）

除分配器外，运行时依赖类型非常适合**零存储开销的容器索引、图节点句柄与 arena 句柄**：

```flurry
pub struct NodeIndex
where
    quote .graph: lift *Graph,
{
    idx: u32,
}
```

- `NodeIndex<g1.ref>` 与 `NodeIndex<g2.ref>` 在类型层静态隔离，绝不会把图 A 的索引误用于图 B，且每个 `NodeIndex` 只占 4 字节！
- 当需要把依赖环境连同闭包或动态接口一起传出作用域时，使用 `%c fn(...)` 或 `%c dyn Trait` 显式保留环境，绝不尝试擦除环境到裸 `dyn Trait`。

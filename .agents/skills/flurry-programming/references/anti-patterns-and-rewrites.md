# 「C with `impl`」反模式与地道 Flurry 改写对照

本对照表提炼自本仓库 39 个非调教包的实证审计（58,428 LOC）以及 `library/`、`packages/json_kit*`、`tmp/silver_term` 的实战重构，针对 AI 最常回退的 10 类 C 惯性给出直接改写范式。

---

## 1. 裸 `usize` 地址算术、胖指针猜测与无谓 `unsafe`

**病灶**：复制粘贴 `str_raw_addr(s)` 猜测 `str` 内部布局、传 `(base: usize, start: usize, end: usize)` 三元组、用 `<< 3` 硬编码 `sizeof(f64)`、甚至访问静态数组 `LUT` 都写 `raw_read`。

```flurry
-- 避免：猜胖指针布局 + 裸地址算术 + 丢失可达性
fn str_raw_addr(s: str) -> usize {
    let local = s;
    unsafe { builtin.mem.raw_read(usize, builtin.mem.ptr_addr(local.ref)) }
}

unsafe fn peek_raw(base: usize, pos: usize, end: usize) -> ?u8 {
    return null while pos >= end;
    builtin.mem.raw_read(u8, base.wrapping_add(pos))
}
```

```flurry
-- 推荐：使用 std/builtin 提供的安全原语或带可达性的 Slice / *u8 游标
pub fn first_byte(input: str) -> ?u8 {
    input.byte(0u64)
}

pub fn slice_tail(input: Slice<u8>, start: usize) -> &input ?Slice<u8> {
    return null while start > input.len();
    input.subslice(start, input.len())
}
```

- 读取 `str` 基址确有底层需求时直接调 `s.ptr()`（`library/std/text/utf8.fl:354`、`packages/json_kit_neo/src/reader.fl:60`），绝不手写 `str_raw_addr`。
- 读取静态查表 `Array<u8, 256>` 直接下标 `LUT[b.as(usize)].*`，无需 `unsafe` + `ptr_addr`。
- 通用矩阵/数组步长用 `Slice<T>`、`Vec<T>` 或 `Type.size_of(T)` / `builtin.mem.stride_of(T)`，不硬编码 `<< 3`。

---

## 2. 魔法哨兵与「注释里的 C union」

**病灶**：用 `NO_NODE = 18446744073709551615usize`、`-1i64` 表示缺失，或在注释里写「当 `payload == null` 时 `next` 字段实际是 `next_free`」。

```flurry
-- 避免：魔法哨兵 + 字段含义靠注释切换
const NONE_IDX: usize = 18446744073709551615usize;

struct LruNode where K, V {
    payload: ?Tuple<K, V>,
    prev: usize, -- NONE_IDX when head
    next: usize, -- next_free when vacant!
}
```

```flurry
-- 推荐：OptionCase 零开销空值句柄 + 显式代数和类型
pub struct NodeId {
    raw: u32,
}

derive Clone, Copy, Eq, Debug for NodeId;

impl OptionCase for NodeId {
    fn option_case_is_some(*self) -> bool = self.raw.* != u32.MAX;
    unsafe fn option_case_null() -> Self = NodeId { raw: u32.MAX }
}

enum LruSlot where K, V {
    occupied {
        key: K,
        value: V,
        prev: ?NodeId,
        next: ?NodeId,
    },
    vacant {
        next_free: ?NodeId,
    },
}
```

收益：`Type.size_of(?NodeId) == 4`（零额外 tag 字节），同时彻底消灭哨兵混入算术和状态错读。

---

## 3. 算术位打包、裸整型标志与十进制 ASCII 魔法数

**病灶**：用 `* 536870912u32`、`/ 65536u32 % 256u32` 做位打包；用 `O_RDWR + O_NOCTTY`（加法！）拼 POSIX 标志；到处写 `34u8`/`92u8`/`58u8`/`123u8`。

```flurry
-- 避免：乘除取模拆位 + 加法拼标志 + 十进制魔法数
let r = (rgb / 65536u32) % 256u32;
let flags = O_RDWR + O_NOCTTY; -- 若标志已有重叠位会直接算错！
if b == 9u8 or b == 10u8 or b == 13u8 or b == 32u8 { ... }
```

```flurry
-- 推荐 1：BitVec 代数切片/拼接（语义清晰且直通 bitvec_opt）
pure fn unpack_rgb(rgb: u32) -> Tuple<u8, u8, u8> {
    let bits = rgb'bitvec;
    (bits[16..24].as(u8), bits[8..16].as(u8), bits[0..8].as(u8))
}

pure fn pack_key(gen: u32, idx: u32) -> u64 = (gen'bitvec ++ idx'bitvec).as(u64);

-- 推荐 2：1 字节位域结构（普通字段语法、零掩码手算）
^attrs.packed.bit
pub struct CellAttrs {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    inverse: bool,
    hidden: bool,
    strikethrough: bool,
}

-- 推荐 3：离散标签 pattern enum + 分组变体表达字节语法
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum AsciiClass {
    ws.{
        tab = 0x09,
        lf = 0x0A,
        cr = 0x0D,
        space = 0x20,
    },
    digit: 0b00110 (lo: BitVec<3>),
    d8 = 0x38,
    d9 = 0x39,
}
```

- 确需对整数做 POSIX 位或/位与时，使用 `builtin.math.bit_or(a, b)` / `'bitvec` 的 `or`/`and`，**绝不用 `+`**。
- 简单非协议枚举场景的字节字面量用具名 `const BYTE_QUOTE: u8 = 0x22u8;` 或字符常量，绝不散落裸十进制数。

---

## 4. 冗长 `match` 壳、C 风格返回码与连续 `if` 阶梯

**病灶**：全库数百次重复 `let v = opt match { x? => x, null => return ... };`、`match { _? => true, null => false }`、17 连 `if raw == N { return ...; }`、返回 `i32`（`0`/`-1`）或 `bool` 掩盖错误。

```flurry
-- 避免：嵌套 match + if 阶梯
fn decode(input: ?u32) -> !AppErr str {
    let code = input match {
        c? => c,
        null => return error AppErr.Missing,
    }
    if code == 200u32 {
        return "OK";
    }
    if code == 404u32 {
        return "Not Found";
    }
    if code == 500u32 {
        return "Internal Server Error";
    }
    error AppErr.UnknownCode
}
```

```flurry
-- 推荐：let? else + match（或 when / ?T 组合子 / ! {} / .use(adaptor)）
fn decode(input: ?u32) -> !AppErr str {
    let code? = input else { return error AppErr.Missing; }
    code match {
        200u32 => "OK",
        404u32 => "Not Found",
        500u32 => "Internal Server Error",
        _ => error AppErr.UnknownCode,
    }
}
```

更多单行替换速查：
- `opt match { _? => true, null => false }` → `opt.is_some()`
- `opt match { x? => x, null => fallback }` → `opt.unwrap_or(fallback)`
- `res match { v! => v, error e => return error map(e) }` → `res! { _ as e => return error map(e), }` 或 `res.use(adaptor)!`
- `if cond { a } else { b }`（纯标量短表达式）→ `cond.select(a, b)`
- `if bad { return error E.Bad; }` → `return error E.Bad while bad;`

---

## 5. 手动 `while i < n` 计数循环与自由 C 函数汤

**病灶**：用 `var i: usize = 0usize; while i < n { ... i = i.wrapping_add(1usize); }` 写普通范围遍历；写 10–12 个参数的自由函数把 8 个 `*Vec` scratch buffer 一路传到底；每次搜索重新分配 7 个临时 `Vec`。

```flurry
-- 避免：自由函数 + 8 个临时缓冲参数 + 手动 while 计数
fn expand_eps(insts: *Vec<Inst>, stack: *Vec<usize>, visited: *Vec<u32>, ...) {
    var i: usize = 0usize;
    while i < insts.len() {
        ...
        i = i.wrapping_add(1usize);
    }
}
```

```flurry
-- 推荐：可复用执行上下文结构体 + 固有 impl + for 范围迭代
pub struct PikeVm
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    stack: Vec<usize, .A = A, .allocator = allocator>,
    visited: Vec<u32, .A = A, .allocator = allocator>,
    gen: u32,
}

impl PikeVm<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn reset(*self) {
        self.stack.clear();
        self.gen.* +%= 1u32;
    }

    fn expand_eps(*self, insts: Slice<Inst>) {
        for i in 0usize..insts.len() {
            ...
        }
    }
}
```

---

## 6. 泄漏 `!AllocErr` 与重复粘贴 `Id<alloc>` 分支

**病灶**：公开函数直接暴露 `!AllocErr` 给默认分配器调用方，或在每个方法体内复制粘贴 15 行 `inline if Id<alloc> == Id<DefaultAllocator.default> { ... abort ... } else { ... }`。

```flurry
-- 推荐：私有 *_alloc 返回 !AllocErr + 公开入口一行 deliver_alloc<alloc>
fn to_owned_alloc(*self) -> !AllocErr String<.A = A, .allocator = alloc> {
    let len = self.raw_len.*;
    return String<.A = A, .allocator = alloc>.new() while len == 0usize;
    var buf = Vec<u8, .A = A, .allocator = alloc>.with_capacity(len)!;
    ...
}

pub fn to_owned_string(*self) -> !DecideAllocErr(alloc) String<.A = A, .allocator = alloc> {
    deliver_alloc<alloc>(self.to_owned_alloc())
}
```

当需要同时合并领域错误 `DomainErr` 时，返回 `!DecideAllocErr(alloc) !DomainErr T`（默认分配器下归约为 `!DomainErr T`，自定义分配器下归约为 `![AllocErr, DomainErr] T`），并用一个小型私有辅助函数统一适配，避免处处复制分支。

---

## 7. 中途早退破坏容器不变量 & 静默丢弃错误

**病灶**：
- `let node = take_node(self, id); ... helper()!; put_node(self, id, node);` — 一旦 `helper()!` 早退，容器里永久残留一个空占位节点！
- 部分初始化结构体时在 6 个错误分支手写重复的 `drop_initialized_fields(mask)`。
- 用 `let _ = self.free_nodes.push(id);` 静默忽略 OOM。

```flurry
-- 推荐：小型 RAII Guard 在 Drop 中自动维护恢复/清理不变量
struct PartialInitGuard where T {
    slot: *MaybeUninit<T>,
    initialized: bool,
}

impl Drop for PartialInitGuard<T> where T {
    fn drop(*self) {
        return while not self.initialized.*;
        unsafe { self.slot.*.assume_init_drop(); }
    }
}
```

原则：
- 在容器中就地修改节点优先通过借用指针 `*Node` 操作；确需临时借出且可能早退时，用 RAII guard 在 `Drop` 中自动归还或回滚。
- 任何会破坏数据结构不变量的 fallible 操作（如 `push`/`insert`/`write_all`）**必须传播或显式恢复**，禁止 `let _ = ...`。

---

## 8. 「假反射」与复制粘贴 17 份同类句柄

**病灶**：
- 注释写「用 `meta.reflection` + `inline for` 校验所有字段」，正文却手写 20 个 `inline if Type.predicates.has_field(Ps, .x)` 并静默忽略拼写错误字段。
- 复制粘贴 17 个结构完全相同的 `{ raw: u64 }` FFI 句柄结构体，结果漏给其中 10 个实现 `OptionCase` 和 `Drop`。

```flurry
-- 推荐 1：真编译期反射遍历全部字段，拒绝未知或错类型字段
comptime fn validate_props(comptime Ps: Type) {
    const names = meta.reflection.struct_field_names(Ps);
    const types = meta.reflection.struct_field_types(Ps);
    inline for i in 0..names.len() {
        const name: Symbol = names[i];
        const fty: Type = types[i];
        name match {
            .gap => {
                inline if fty != f32 {
                    meta.compilation.err("property `gap` must have type `f32`");
                }
            },
            .padding => {
                inline if fty != f32 {
                    meta.compilation.err("property `padding` must have type `f32`");
                }
            },
            _ => meta.compilation.err("unknown layout property"),
        }
    }
}

-- 推荐 2：用泛型 phantom tag 统一强类型零开销 FFI 句柄
pub struct VkHandle where Tag: Type {
    raw: u64,
}

impl OptionCase for VkHandle<Tag> where Tag: Type {
    fn option_case_is_some(*self) -> bool = self.raw.* != 0u64;
    unsafe fn option_case_null() -> Self = VkHandle<Tag> { raw: 0u64 }
}
```

---

## 9. 忽视状态机替代方案：手写大枚举 vs 代数效应协程

**病灶**：为交互式拖拽、流式事件解析、多阶段协议手写 `enum DragState { idle, dragging { anchor, ... }, settling { ... } }` + 大型 `step(*self, ev)` `match` 分派。

```flurry
-- 推荐：基于代数效应与有界栈池的直行协程（源自 tmp/silver_term/src/controller.fl）
pub fn term_selection_coroutine(
    metrics: ViewportMetrics,
    sink: *SelectionSink,
) -> #pull_event CoroutineStep {
    while true {
        pull_event()# match {
            .pointer_down(pt) => {
                let anchor = metrics.pixel_to_cell(pt);
                sink.begin(anchor);
                while true {
                    pull_event()# match {
                        .pointer_move(p) => sink.update(metrics.pixel_to_cell(p)),
                        .pointer_up(p) => {
                            sink.finish(metrics.pixel_to_cell(p));
                            break;
                        },
                        .unmount => return CoroutineStep.done,
                        _ => {},
                    }
                }
            },
            .unmount => return CoroutineStep.done,
            _ => {},
        }
    }
    CoroutineStep.done
}
```

何时选状态机 vs 协程：
- **每字节极速词法/流式解析**（如 `VtParser`、`JsonReader`）：用紧凑值类型游标 + `pattern enum` `match`（单周期吞吐）。
- **多阶段业务流程、UI 手势、取消/清理编排、异步控制链**：用代数效应 + `TypedContinuation` / `BoundedStackPool`（编译期 `require_bounded_stack_bytes` 静态校验栈界，直行代码且自动 `Drop` 清理）。

---

## 10. 造轮子与孤岛包

**病灶**：自己手写残缺 UTF-8 编解码（漏 4 字节 emoji）、手写 12 字节整数转 ASCII、自己写 `dlopen`/`dlsym` 裸 `usize` 绑定、且全包 0 个标准 trait 与 Tier 2 协议实现。

- UTF-8 / UTF-16 / 十六进制：直接复用 `std.text.utf8.{Utf8Byte, encode_utf8_raw, decode_utf8_step, validate_utf8_slice, decode_utf16_surrogate_pair, parse_hex4_bytes}`。
- 借用/拥有一体字符串：直接复用 `std.string.CowStr`（24 字节，零拷贝借用）。
- 动态/静态 C 库：直接复用 `std.ffi.c.{StaticLink, DynamicLink, Ptr, ConstPtr}` + `std.ffi.with_cstr`。
- SIMD / SWAR：直接复用 `std.simd.{Simd, NativeSimd, Mask, swar, bytes}`。
- 生态协议：动笔前先查 `ecosystem/` 27 个 Tier 2 协议包，避免重复发明孤岛接口。

# 13. unsafe 边界、union 与 C FFI

**语言：** [English](../../../tutorial/13-unsafe-boundaries-unions-and-c-ffi.md) · 简体中文

系统编程不可避免会触及编译器无法自动证明的边界：原始内存地址、无标签的 C `union` 布局、硬件寄存器以及外部 C 库。Flurry 通过显式的 `unsafe` 边界门控、C ABI `union` 类型、`^attrs.abi(.c)` 调用约定，以及 `std.ffi` 中带类型的 FFI 封装，将这些边界清晰地隔离出来。

## `safe` 与 `unsafe` 的边界

Flurry 将代码划分为三个安全等级：`safe`（默认）、`unsafe`（由程序员显式审计并承担责任）以及 `verified`（由验证器机器检验的形式化证明，见[第 30 章](30-progressive-contracts-and-verified-code.md)）。

**`unsafe` 既不会关闭 Flurry 的类型系统，也不意味着“没有规则”。** 进入 `unsafe` 只是把编译器无法自动证明的特定前置条件——例如原始指针的有效性、对齐要求、当前激活的 `union` 成员或外部 ABI 契约——从编译器移交给作者手工担保。

### `unsafe fn` 与 `unsafe { ... }` 块

当函数依赖调用方保证编译器无法自行验证的前置条件时，将其标记为 `unsafe fn`。在 `safe` 代码中调用 `unsafe fn` 必须显式包裹在 `unsafe { ... }` 块内：

```flurry
use std.prelude.*;

-- 调用方必须保证 `dst` 与 `src` 有效、对齐、
-- 在 `len` 字节范围内均已初始化，且两块区域互不重叠。
unsafe fn copy_raw_bytes(dst_addr: usize, src_addr: usize, len: usize) {
    builtin.mem.copy_bytes_nonoverlapping(dst_addr, src_addr, len);
}

-- 安全封装层统一检查不变量，并将 `unsafe` 块收敛在最小范围内。
pub fn copy_into_slice(dst: Slice<u8>, src: Slice<u8>) -> bool
where
    requires separated(dst, src),
    outcomes read(src) and write(dst),
{
    return false while src.len() > dst.len();
    return true while src.is_empty();
    unsafe {
        copy_raw_bytes(dst.as_addr(), src.as_addr(), src.len());
    }
    true
}
```

尽量将 `unsafe { ... }` 块保持短小，并封装在 `safe` 函数内部：在跨越边界前先完成长度边界、空值与对齐检查。

### `unsafe trait` 与 `unsafe impl`

当某个 trait 要求实现者遵守编译器无法自动校验的语义不变量（例如用于 niche 布局优化的 `OptionCase`，或下例中的 `AlignedBlock`）时，应将其声明为 `unsafe trait`。实现者通过 `unsafe impl` 显式承接该义务：

```flurry
pub unsafe trait AlignedBlock {
    fn base_addr(*self) -> usize;
    fn alignment(*self) -> usize;
}

pub struct PageBuffer {
    addr: usize,
}

unsafe impl AlignedBlock for PageBuffer {
    fn base_addr(*self) -> usize {
        self.addr.*
    }

    fn alignment(*self) -> usize {
        4096usize
    }
}
```

编写 `unsafe impl` 并**不会**把其中的方法体隐式变成 `unsafe` 块；方法体内若执行任何不安全操作，依然需要显式的 `unsafe { ... }` 块或 `unsafe fn`。

### 其他 `unsafe` 门控点

除原始指针读写、`union` 实例访问和 FFI 调用外，Flurry 还用 `unsafe` 守卫另外两类底层边界：

- **访问 `static var`**：读取、写入或对可变全局存储（`static var`）取 `.ref` 都必须处于 `unsafe` 中（日常安全全局状态应优先使用不可变 `static` 配合 `AtomicU64` 等 `Sync` 原语）。
- **目标 ISA 特性（`^attrs.compilation.target_feature`）**：调用需要超出基线目标 CPU 特性的函数时，需在运行时完成 CPU 特性探测后，在 `unsafe { ... }` 中调用。

## `union`：无标签共享存储

`union` 将两个或多个固定大小的成员类型存放在**同一段重叠内存**中，遵循目标平台的 C ABI union 大小与对齐规则。与 `enum` 不同，`union` 不带判别标签，也不会追踪当前究竟是哪个成员处于激活状态：

```flurry
use std.prelude.*;

union Number {
    integer: i32,
    real: f32,
}

unsafe fn replace_with_real(slot: *Number, value: f32) {
    slot.* = Number.real(value);
}

test union_construction_and_unsafe_access {
    -- 通过显式成员构造是安全的：它只初始化一片全新存储。
    var slot = Number.integer(12i32);

    -- 构造之后的所有读取、写入与覆写都必须在 `unsafe` 中执行。
    unsafe {
        let initial = slot.integer;
        assert_eq(initial, 12i32);
        replace_with_real(slot.ref, 1.5f32);
    }

    -- 布局查询仍可在编译期正常使用，不涉及执行 union 实例。
    assert(Type.size_of(Number) >= Type.size_of(i32));
}
```

每个 `union` 都严格受五条规则约束：

| `union` 上的操作 | 是否需要 `unsafe` | 核心语义规则 |
|---|---|---|
| `Number.integer(12i32)`（构造） | 否（若载荷构造本身安全） | 使用所选成员初始化一片新存储 |
| 读取 `slot.integer` / `slot.real` | **是** | 由程序员保证该成员当前处于激活且有效状态 |
| 覆写 `slot.* = Number.real(x)` | **是** | 不对先前成员执行 `Drop.drop` |
| 获取成员指针或视图 | **是** | `union` 各成员内存重叠，不满足 `separated` |
| 在 `comptime` 中求值 `union` 实例 | 禁止 | `union` 实例不在编译期虚拟机中执行（`Type.size_of` / `Type.align_of` 仍可用） |

进入 `unsafe` 不会让非法位模式变成合法值：把超出有效范围的整数位模式重新解释为 `bool`、`char` 或稀疏离散标签 `enum` 依然属于未定义行为。只要应用代码需要安全的运行时判别，就应直接使用带载荷的 `enum`。

## C 调用约定（`^attrs.abi(.c)`）

Flurry 通过属性 `^attrs.abi(.c)` 声明外部调用约定（不使用 `extern "C"`）。将 `^attrs.abi(.c)` 标注在导出函数或 C 回调函数上，编译器即按目标平台的 C ABI 生成调用接口：

```flurry
use std.ffi.c;

^attrs.abi(.c)
pub fn add_numbers(a: c.c_int, b: c.c_int) -> c.c_int {
    a + b
}
```

请优先使用 `std.ffi.c` 提供的 C ABI 基础类型别名（`c.c_char`、`c.c_int`、`c.c_uint`、`c.c_long`、`c.c_ulong`、`c.c_size_t`、`c.c_ssize_t`、`c.void`），以确保整数位宽与当前目标平台一致（例如 `c_long` 在 Windows 和 32 位目标上为 32 位，在 64 位 Unix 目标上为 64 位）。

## 安全地使用 `std.ffi`

`std.ffi` 模块将不可信的 C 指针与 NUL 结尾字符串，与 Flurry 的安全 `*T` 和 `str` 类型清晰隔离。

### C 指针：`c.Ptr<T>` 与 `c.ConstPtr<T>`

`std.ffi.c.Ptr<T>`（可变 `T*`）和 `std.ffi.c.ConstPtr<T>`（`const T*`）均表示**非空** C 指针。可空 C 指针原生写作 `?c.Ptr<T>` 与 `?c.ConstPtr<T>`，借助 `OptionCase` 实现零额外空间开销：

```flurry
use std.ffi.c;
use std.prelude.*;

fn read_optional_c_int(raw: ?c.ConstPtr<c.c_int>) -> ?c.c_int {
    let ptr? = raw else { return null; }
    -- 解引用 C 指针需要 `unsafe`：调用方必须保证
    -- `ptr` 指向存活、对齐且已初始化的 `c_int` 存储。
    unsafe { ptr.read() }
}
```

原始地址、Flurry 指针与 C 指针之间的转换都是显式的：

- `c.Ptr<T>.from_raw(addr) -> ?c.Ptr<T>` 检查地址是否为 `0usize`，为零时返回 `null`。
- `c.Ptr<T>.from_flurry_ptr(p)` 从 Flurry `*T` 提取地址并构造 C 指针。
- `unsafe { ptr.read() }`、`unsafe { ptr.write(val) }` 以及 `unsafe { ptr.as_flurry_ptr() }` 在显式 `unsafe` 审计边界内跨回内存访问。

### NUL 结尾的 C 字符串（`with_cstr`、`with_c_ptr`、`CString`）

Flurry 的 `str` 切片按长度定界存储 UTF-8 字节，**不**保证末尾带有 NUL 字节（`0u8`）。将文本传给 C API 前，需要检查是否包含内部 NUL 字节并在末尾补上 `0u8`。`std.ffi.with_c_ptr` 对短字符串（小于 4096 字节）直接在栈上完成零堆分配转换，更长的字符串则自动回退到 `CString`：

```flurry
use std.ffi.{NulErr, c, with_c_ptr}
use std.prelude.*;

fn inspect_c_path(path: str) -> !NulErr usize {
    with_c_ptr(path, |cptr| do {
        -- `cptr` 类型为 `c.ConstPtr<c.c_char>`，在本次回调期间以 NUL 结尾。
        -- `with_c_ptr` 强制要求 `nonescaping_args`，因此 `cptr` 无法逃逸出回调。
        cptr.addr()
    })
}
```

如果 `path` 内部含有 `0u8`，`with_c_ptr` 会返回 `error NulErr.InteriorNul { pos: pos }`。若需要长期持有的 C 字符串，可构造 `std.ffi.CString.new(text)` / `try_new(text)`，或用 `std.ffi.CStr` 包装借用的 NUL 结尾缓冲区。

### 链接外部 C 库（`c.StaticLink`、`c.DynamicLink` 与 `c.DynamicLib`）

`std.ffi.c` 提供编译期库类型构造器与底层运行时加载句柄：

- **`c.StaticLink("m") { ... }`**：通过花括号扩展调用语法（`symbol: descriptor`）在编译期发出链接指令（`-l<lib>`）并生成零大小静态命名空间类型（返回 `!LinkErr Type`）。顶层 `const` 绑定需用 `match` 或 `.expect(...)` 显式消去 `LinkErr`。
- **`c.DynamicLink { ... }`**：在编译期构造带类型的动态库句柄类型（返回 `!LinkErr Type`），在运行时通过 `.instantiate("libm.so.6")` 加载共享库，并将必需符号与弱符号解析为带类型的方法或 `?FnTy` 字段。
- **`c.func(ret, ...args, ...)`**：在 `StaticLink` / `DynamicLink` 花括号内构造细粒度函数描述符，支持 `.callconv`、`.weak`、`.variadic`、`.link_name` 与 `.non_null_return` 等命名选项。返回 `c.Ptr<T>` / `c.ConstPtr<T>` 的 C 函数默认包装为 `?c.Ptr<T>` / `?c.ConstPtr<T>` 并附带自动判空检查，除非在 `c.func(...)` 中显式传入 `.non_null_return = true`。
- **`c.DynamicLib.open("libm.so.6")`**：更底层的运行时共享库句柄（返回 `!LinkErr DynamicLib`），通过 `Drop` 确定性释放句柄，并在 `unsafe` 中通过 `require_symbol` 或 `weak_symbol` 解析符号。

```flurry
use std.ffi.c;

const LibM: Type = c.StaticLink("m") {
    sin: fn(f64) -> f64,
    c_cos: c.func(f64, f64, .link_name = "cos"),
    missing_weak: c.func(i32, .weak = true),
} match {
    t! => t,
    error _ => c.void,
};

const DynLibC: Type = c.DynamicLink {
    -- 默认返回 `?c.Ptr<c.void>`；若需关闭自动判空包装，在 `c.func(...)` 中传入 `.non_null_return = true`。
    malloc: fn(usize) -> c.Ptr<c.void>,
    free: fn(c.Ptr<c.void>) -> void,
    getenv: c.func(c.ConstPtr<u8>, c.ConstPtr<u8>),
} match {
    t! => t,
    error _ => c.void,
};
```

## 原始指针契约检查清单

每当你编写触及原始地址的 `unsafe { ... }` 块（如 `builtin.mem.raw_read`、`raw_write`、`c.Ptr<T>.read` 或 `c.Ptr<T>.as_flurry_ptr`）时，跨越边界前请逐一核对五项不变量：

1. **存活性（Liveness）**：底层栈槽、堆块或 C 分配块在整个访问期间（以及返回的任意 `*T` 视图存活期间）都必须保持存活。
2. **已初始化（Initialization）**：读取的每个字节都已初始化，并且构成目标类型 `T` 的合法值。
3. **对齐（Alignment）**：对于对齐读写，数值地址必须满足 `Type.align_of(T)`。
4. **边界与无回绕（Bounds and non-overflow）**：地址算术（`addr +% offset` 或 `ptr.add(count)`）必须停留在同一块有效分配内部，不发生回绕越界。
5. **清理纪律（Cleanup discipline）**：原始写入与 `union` 覆写不会对被覆盖的旧资源隐式运行 `Drop`，对非 `Copy` 类型执行原始读取时也不能复制出一份重复的独占 `Drop` 义务。

## 小结

- `unsafe fn`、`unsafe { ... }` 与 `unsafe trait` / `unsafe impl` 将无法自动证明的操作局部化；应将其收口在边界清晰、做好检查的 `safe` 封装函数内部。
- `union` 提供符合 C ABI 的重叠共享存储：通过 `Union.member(val)` 构造是安全的，构造后的读写与覆写需在 `unsafe` 中执行，且覆写不触发旧成员的 `Drop`。
- 使用 `^attrs.abi(.c)` 声明 C 调用约定（而非 `extern "C"`），并采用 `std.ffi.c` 提供的平台无关 C 类型别名。
- 通过 `c.Ptr<T>` / `?c.Ptr<T>` 将 C 原始指针与 Flurry `*T` 隔离开，并使用 `std.ffi.with_c_ptr` / `with_cstr` / `CString` 安全处理 NUL 结尾的 C 字符串。

---

**上一章：** [12. 位向量 BitVec 与位级模式匹配](12-bitvec-and-bit-level-patterns.md) · **目录：** [教程首页](README.md) · **下一章：** [14. 实战：文件 I/O、格式化与键值索引](14-working-with-host-io-and-files.md)

**权威参考：**
- [安全等级](../docs/program-verification/safety.md)
- [`union`](../docs/type/user-defined-types/unions.md)
- [Flurry 官方属性键集中规范](../docs/comptime/official-attribute-keys.md)
- [`library/std/ffi/c.fl`](../../../library/std/ffi/c.fl)
- [`library/std/ffi/c_str.fl`](../../../library/std/ffi/c_str.fl)

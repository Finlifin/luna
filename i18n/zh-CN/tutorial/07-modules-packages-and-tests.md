# 07. 模块组织、可见性与内置测试

**语言：** [English](../../../tutorial/07-modules-packages-and-tests.md) · 简体中文

Flurry 直接将包的 `src/` 目录结构映射为模块树，采用“包内默认可见”的三级可见性让同包协作保持简洁，将核心基础能力划分为六个内置包，并在语言层面原生提供具名 `test` 块。

本章介绍文件如何自动成为模块、`use` 与 `pub use` 的名称解析规则、三级可见性、哪些内置 prelude 会自动导入，以及如何编写源码级测试。

## 基于文件系统的模块树

你无需手动维护 `mod foo;` 清单来注册源文件。`src/` 下的每一个 `.fl` 文件和子目录都会确定性地映射为一个模块：

| `src/` 下的路径 | 对应模块 | 说明 |
|---|---|---|
| `src/main.fl` 或 `src/lib.fl` | **包根模块** | 顶层声明直接位于包根下 |
| `src/codec.fl` | 文件模块 `codec` | 文件内容即 `codec` 的模块体 |
| `src/net/` | 目录模块 `net` | 即使目录下没有 `mod.fl` 也合法 |
| `src/net/mod.fl` | 目录模块 `net` 的模块体 | 附着在 `net` 上，**不会**创建 `net.mod` |
| 内联 `mod limits { ... }` | 子模块 `limits` | 与文件和目录模块共享同一命名槽位 |

参考如下目录结构：

```text
src/
├── lib.fl
├── codec/
│   ├── mod.fl
│   └── frame.fl
└── util/
    └── checksum.fl
```

- 即使没有 `util/mod.fl`，`util` 仍是合法的目录模块，`util.checksum` 是其子文件模块。
- `codec/mod.fl` 为 `codec` 提供模块体与对外再导出，并与子模块 `codec.frame` 并列存在。
- **禁止隐式合并：** 同时存在 `src/codec.fl` 与 `src/codec/`，或在已有 `src/codec.fl` 的同级再写内联 `mod codec { ... }`，都会触发静态重复模块冲突。
- **全量源码检查：** `src/` 中的所有 `.fl` 文件都会被解析与类型检查，即使当前尚未被任何地方导入。

## 路径、`use` 导入与再导出

所有模块与成员路径统一使用**点分隔**（`std.collections.HashMap`）。Flurry 不使用 `::`，也没有 `super` 关键字。

### 导入名称

```flurry
use std.prelude.*;
use std.collections.HashMap;
use codec.{
    frame.Header as WireHeader,
    encode_frame,
}
```

在 `use` 语句中，**前导点 `.`** 表示向上导航一层静态容器（`mod` 或无参 `struct` / `enum` / `union`），连续多个点（`..`）表示向上跨越多层，但绝不会越过包根：

```flurry
struct RootConfig {}

mod codec {
    struct LocalBuffer {}

    mod decoder {
        use .LocalBuffer;    -- 父级静态容器（`codec`）
        use ..RootConfig;    -- 祖父级静态容器（包根）

        fn make_pair() -> Tuple<LocalBuffer, RootConfig> {
            (LocalBuffer {}, RootConfig {})
        }
    }
}
```

注意语法区分：前导 `.` **仅在 `use` 路径内部**表示父级导航；在表达式与模式中，`.name` 表示 `Symbol` 字面量或目标类型已知的枚举变体简写。

### 统一命名空间与遮蔽

类型、值、函数、模块与循环标签共享**同一个统一命名空间**。名称查找从最内层词法作用域向外逐层检索，并在首个命中的帧停止，不做跨类别回退：

- 在同一作用域帧内，直接声明与显式 `use` 导入优先于通配导入（`use a.*;`）。
- 两个通配导入引入**同一个规范声明身份**时自动去重；若两个通配导入在同一名称下引入了**不同的声明**，只有在实际使用该名称时才报告歧义（可通过显式 `use` 或全限定路径消歧）。
- 在包根导入的成员（如 `use std.prelude.*;` 引入的 `println`）在子模块内词法可见，但**不会**成为子模块的导出成员（`codec.println` 会被拒绝）。

### 显式公开再导出（`pub use`）

要构建清晰的对外 API 门面，使用 `pub use` 显式列出再导出项：

```flurry
-- 位于 `src/codec/mod.fl`：
pub use frame.{Header, decode_header}

-- 编译期错误（E4015）：禁止公开通配再导出
-- pub use frame.*;
```

禁止 `pub use path.*;`（`E4015`）保证了每个模块的公开导出集合在单遍中显式闭合。包内便利用途的局部通配导入（`use path.*;` 与 `private use path.*;`）仍然允许。

## 三级可见性

Flurry 提供三级可见性，统一适用于模块、函数、结构体、结构体字段、方法以及 `use` 绑定：

| 修饰符 | 可见范围 | 典型用途 |
|---|---|---|
| *（无修饰）* | **整个定义包内部**（默认） | 同包内各模块之间协作 |
| `private` | **所属模块及其后代子模块** | 内部不变量、隐藏实现模块 |
| `pub` | **所有包**（经由合法可达路径） | 对外公开 API |

```flurry
-- 位于库包 `transport` 根模块：
private mod backend {
    pub struct Packet {
        pub version: u8,
        private raw_flags: u8,
    }

    pub fn protocol_version() -> u8 {
        1u8
    }

    fn internal_scratch() -> usize {
        64usize
    }
}

-- 合法：包根可访问 `private mod backend`，且原始声明均为 `pub`
pub use backend.{Packet, protocol_version}

-- 编译期错误：`pub use` 不能将包内默认可见或 `private` 项提权为 `pub`
-- pub use backend.internal_scratch;
```

两条规则使门面封装清晰可控：

1. **直接路径遍历逐段检查：** 外部包不能写 `transport.backend.Packet`，因为 `backend` 为 `private`。
2. **`pub use` 提供经校验的公开入口而不提权：** 外部包可以导入 `transport.Packet` 与 `transport.protocol_version`，因为两者的原始声明都是 `pub`；链式别名绝无法将无修饰或 `private` 声明提升为 `pub`。

## 六个内置包与 Prelude

Flurry 的基础标准设施严格组织在**六个内置包**中：

| 包名 | 职责 | 自动导入 Prelude？ |
|---|---|---|
| `builtin` | 原始类型（`u32`、`bool`、`char`、`str`、`Array`、`Slice`、`Tuple`）、核心 trait（`Once`、`Copy`、`Clone`、`Drop`、`Eq`、`Ord`）与 `math` | **是**（`builtin.prelude.*`） |
| `meta` | 编译期反射、`meta.List<T>`、AST / 词元类型、宏接口 | **是**（`meta.prelude.*`） |
| `build` | 当前构建实例元数据（`build.mode`、`build.target`） | **是**（`build.prelude.*`） |
| `attrs` | 带类型属性（`^attrs.abi(...)`、`^attrs.packed.*`、`^attrs.layout.*`） | **是**（`attrs.prelude.*`） |
| `verification` | 程序验证词汇表（`Set`、`Map`、规格辅助项） | **是**（`verification.prelude.*`） |
| `std` | 堆集合（`Vec`、`HashMap`）、`String`、`mem` 分配器、I/O、格式化、断言、操作系统服务 | **否** —— 需显式写 `use std.prelude.*;` |

需要记住三条要点：

- **五个默认 prelude，一个按需 prelude：** 每个用户包都会在包根自动以普通通配形式导入 `builtin`、`meta`、`build`、`attrs` 与 `verification` 的 prelude（提供者包自身不会注入自己的 prelude）。`std.prelude` 始终按需通过 `use std.prelude.*;` 引入，以保证独立环境或极简包保持零标准库依赖。
- **`math` 归属 `builtin`：** `math` 位于 `builtin.math` 并由 `builtin.prelude` 导出，不会另立第七个内置包。
- **无特权遮蔽：** 默认 prelude 遵守普通通配优先级，任何本地声明或显式 `use` 都可以干净地遮蔽 prelude 中的同名项。

## 编写源码级测试

测试是语言一等公民，直接通过 `test name { ... }` 写在被测代码旁（测试块必须带有标识符名称——不得写成无名 `test { ... }` 或字符串名 `test "name"`）。

运行时断言由 `std.prelude.*`（底层为 `std.panic.assertions`）提供：

- `assert(cond)` 与 `assert(cond, .message = "...")`
- `assert_eq(left, right)` 与 `assert_ne(left, right)`（按值比较）
- `assert_eq_ref(left.ref, right.ref)` 与 `assert_ne_ref(left.ref, right.ref)`（按指针比较，避免移动 `String` 或 `Vec` 等非 `Copy` 值）

```flurry
use std.prelude.*;

fn clamp_u8(val: i32) -> u8 {
    return 0u8 while val < 0;
    return 255u8 while val > 255;
    val.as(u8)
}

test clamp_u8_boundaries {
    assert_eq(clamp_u8(-10), 0u8);
    assert_eq(clamp_u8(42), 42u8);
    assert_eq(clamp_u8(999), 255u8);
}

test string_assertion_without_moving {
    let greeting = String.from_str("flurry");
    let expected = String.from_str("flurry");
    -- 通过指针借用比较，调用后 `greeting` 仍可继续使用
    assert_eq_ref(greeting.ref, expected.ref);
    assert_eq(greeting.len(), 6usize);
}

-- 编译期错误：
-- test { assert(true); }           -- 缺少测试标识符名称
-- test "named" { assert(true); }   -- 测试名必须是标识符，不能是字符串
```

每个 `test` 块在独立作用域中运行，退出时按确定性顺序执行资源清理（`Drop`）。基于 CMTT 引用的可复用测试夹具（`template test`）将在第 4 部分介绍。

## 本章要点

- 模块树直接映射 `src/` 目录结构（`name.fl`、`name/`、`name/mod.fl` 以及内联 `mod`）；同级不可同时存在 `name.fl` 与 `name/`。
- 全语言统一使用点分隔路径，前导 `.` 仅在 `use` 内用于父级导航，`pub use` 必须显式列举（禁止 `pub use path.*;`，触发 `E4015`）。
- 无修饰声明默认为**包内可见**；`private` 限于当前模块及其子模块；`pub` 在路径可达时对外包公开。
- 五个内置 prelude（`builtin`、`meta`、`build`、`attrs`、`verification`）自动导入；`std.prelude` 需显式 `use std.prelude.*;`。
- 源码测试使用具名 `test my_test { ... }`，配合 `assert`、`assert_eq` 与 `assert_eq_ref` 编写。

---

**上一章：** [06. 函数、方法与参数协议](06-functions-methods-and-parameters.md) · **目录：** [教程首页](README.md) · **下一章：** [08. 仿射值、Copy / Clone 与确定性清理](08-affine-values-copy-clone-and-drop.md)

**权威参考：** [模块与源文件](../docs/code-organization/modules-and-sources.md) · [导入与再导出](../docs/code-organization/imports-and-reexports.md) · [可见性](../docs/code-organization/visibility.md) · [内置包](../docs/code-organization/builtin-packages.md) · [作用域、路径与遮蔽](../docs/code-organization/scope-and-paths.md)

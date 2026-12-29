# 提案 0016 — 用 `template where` 复用签名子句

**语言**　[English](../../../../docs/proposal/0016-where-templates.md) · 简体中文

**已采纳 · 已在 Stage-0（`compiler/`）与 `compiler-neo/` 实现 · 2026-12-29**　本提案已采纳。`template where`、`where use` 特化与同时改名、第 4 节通用分配器类型推导规则，以及标准库 `std.mem.{alloc_params, alloc_binding}` 导出均已在 Stage-0 编译器（`compiler/`）、自举编译器（`compiler-neo/`）与 `library/std/mem/` 中落地实现。

[函数模板](../../../../docs/functions/templates.md)能让两个函数共享整个签名。如果 `Vec`、`String` 和一个读文件的函数只想共享选择分配器的三个子句，能否也写一次？

建议把 **一段有序的子句** 作为最小复用单位。库用 `template where` 声明它，使用者把 `use` 放在原来手写子句的位置。判断设计是否成立有一个简单标准。把同一声明改回手写形式，调用者、类型检查器和资源检查器应当看到相同的接口与义务。

## 1. 两种分配器签名

[Vec 的定义](../../../../library/std/collections/vec.fl)里有两种相似的重复。创建容器时，调用者可以省略分配器。给已有容器实现方法时，容器的类型已经确定了分配器。建议由 `std.mem` 分别导出以下两个模板，沿用[现有分配器协议](../../../../library/std/mem/allocator.fl)。

```flurry
pub template where alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}

pub template where alloc_binding {
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
}
```

### 1.1 声明可选策略

```flurry
pub struct Vec
where T, use std.mem.alloc_params
{
    raw_addr: usize,
    raw_len: usize,
    raw_cap: usize,
}
```

对外仍然是 `Vec<T, .A = A, .allocator = allocator>`。例如 `Vec<u8>` 仍选用默认句柄。类型实参中没有模板这一层。下面是一个独立的库使用例，展示如何让自由函数和容器共用同一组默认值。

```flurry
use std.collections.Vec;
use std.mem.{DecideAllocErr, deliver_alloc}

pub fn byte_buffer(capacity: usize)
    -> !DecideAllocErr(allocator) Vec<u8, .A = A, .allocator = allocator>
where use std.mem.alloc_params
{
    deliver_alloc<allocator>(
        Vec<u8, .A = A, .allocator = allocator>.try_with_capacity(capacity),
    )
}
```

模板只提供参数、默认值与约束。函数仍明确写出错误行和交付策略。`byte_buffer(64usize)` 的结果为 `Vec<u8>`。换成自定义实例时，返回类型携带该实例的身份，并保留 `AllocErr`。即使另一个实例具有与默认分配器相同的类型，也只有默认句柄本身享受错误消去。含领域错误的接口仍可写 `!DecideAllocErr(allocator) !IoErr`，`IoErr` 始终保留。

### 1.2 匹配已有身份

下面改写 `Vec.append` 所在的固有实现片段。接收者提供目标分配器，`other` 提供源分配器。用 `as` 同时改名，可以在嵌套作用域复用同一模板。

```flurry
impl Vec<T, .A = A, .allocator = alloc>
where T, use std.mem.alloc_binding
{
    pub fn append(*self, other: *Vec<T, .A = B, .allocator = b>) -> !DecideAllocErr(alloc) void
    where
        use std.mem.alloc_binding as { A = B, alloc = b },
        outcomes self.grow_effect(alloc) and modify(other) and kill(other.buffer()),
    {
        deliver_alloc<alloc>(self.try_append(other))
    }
}
```

方法中那一行 `use` 等价于在原位写入以下子句。

```flurry
B: Type,
requires B :- Allocator,
quote b: lift *B,
```

分配失败由目标 `alloc` 决定。即便 `A == B`，两个句柄仍可指向不同的 arena。两次引入产生独立的形参，调用时也允许传入同一个实例。是否允许对两个具体容器执行操作仍由原资源契约判断。`Drop` 同样使用 `alloc_binding` 从被清理的类型恢复环境，不能重新选择默认值。

## 2. 语法与适用位置

在[语法产生式](../../../../docs/grammar/syntax)的 `template_definition` 和 `clause` 上各增加一个分支。下列 `clause_args` 沿用 `use tmpl<...>` 的子句实参语法，允许显式空的 `<>`。

```text
template_definition += template where id "{" item ("," item)* ","? "}"
item                 = decl_clause | requires_clause | where_use
clause              += where_use
where_use            = use path clause_args? renaming?
renaming             = as "{" rename ("," rename)* ","? "}"
rename               = id "=" id
```

- 使用普通声明的可见性、模块路径和再导出规则。模板名只在子句模板位置表示这段接口。它没有值、类型、可调用入口或主体。
- 允许在已有 `where` 子句列表中组合本地子句和多个模板，包括类型、函数、trait、`impl` 以及已有模板的签名。每个位置按展开后的完整列表执行原有检查。例如 `template test` 仍须恰有一个锚定的主体参数。
- 首版只允许声明子句和仅依赖子句环境的 `requires`，包括嵌套引入。普通参数、`self`、命名结果和实例局部变量均不在模板隐式作用域中。宿主仍可显式书写其他契约。
- `where use p` 引入子句。`fn f use p` 仍要求完整的函数模板。`impl use p` 仍挂载实现。位置或声明种类不符时直接诊断。无需新关键字。

## 3. 绑定、特化和组合

依照[子句依赖顺序](../../../../docs/functions/comptime_fn.md)和[已有签名模板](../../../../docs/functions/templates.md)的实例化规则处理。以下例子同时展示了普通类型参数、依赖默认值和嵌套组合。

```flurry
template where pair_types {
    T,
    .U: Type = T,
}

template where comparable_pair {
    use pair_types,
    requires U :- Eq,
}

template fn choose_right(left: T, right: U) -> U
where use comparable_pair;

fn second use choose_right { right }
```

`second<u8>` 的两个参数都是 `u8`。`second<u8, .U = bool>` 的右参数及结果都是 `bool`。两次实例化都要检查相应的 `Eq` 约束。外层函数模板负责整个签名，内层子句模板只贡献 `T`、`U` 及其约束。

### 3.1 先解析定义，再在使用处建立绑定

1. 在模板定义环境按序解析子句。较晚的域、默认值和约束可以引用先前绑定。自由名保留定义处的声明身份。定义中未绑定的名字在定义处报错，不能靠使用者恰好有同名变量补齐。
2. 在宿主中从左到右处理每次 `use`。路径及显式实参在引入前的环境解析，可使用宿主先前的子句。给每个引入的形参建立新身份，按身份替换内部引用。嵌套使用递归遵循同一规则。
3. 按下表处理特化，再同时改名。将仍开放的槽位按原序放入宿主。已固定的绑定在宿主内可引用，但调用者不能再传入它们。对后续子句、实现头、普通参数、结果、契约及主体采用宿主原有的可见性规则。带主体模板仍遵守自身的上下文接口。
4. 对完整签名检查顺序、重复供给、变参位置、阶段和约束。所有已确定的形成条件在定义时检查，即使没有调用者。仍依赖开放形参的条件随签名保留，在对应实参确定时检查。不得通过缓存或未使用声明跳过检查。

| 引入形式 | 在宿主中得到的接口 |
|---|---|
| `use pair_types` | 保留 `T` 和可选的 `.U`。宿主实例化时才按需使用默认值。 |
| `use pair_types<u8>` | 固定 `T = u8`，并以默认值固定 `U = u8`。 |
| `where X, use pair_types<X, .U = bool>` | 宿主只留下 `X` 供调用者绑定。模板内 `T` 指向 `X`，`U` 固定为 `bool`。 |
| `use std.mem.alloc_params<>` | 显式应用，两个默认值都固定。宿主不再提供分配器覆盖入口。 |
| `use pair_types<>` | 拒绝。显式应用缺少必需的 `T`，也没有其他推断依据。 |

保留尖括号是否出现这一信息十分重要。把 `use std.mem.alloc_params` 误作 `use std.mem.alloc_params<>` 会悄悄移除调用者选择 arena 的能力。显式实参按源码顺序各求值一次，默认值在定义环境按依赖顺序补齐。替换 `quote` 时保留合法的运行时依赖，无须在编译期读取指针。

### 3.2 改名是接口的一部分

`as { A = B, alloc = b }` 左边是模板导出的原名，右边是宿主看到的名字。映射同时生效，未列出的名字保持原样。域、默认值和约束都沿用同一绑定映射。嵌套模板对外暴露组合后的名字。

对可选具名槽位，公开标签也随之改变。例如使用 `alloc_params as { A = OA, allocator = out_alloc }` 后，调用者用 `.OA` 和 `.out_alloc` 覆写默认值。特化实参仍用改名前的标签。应拒绝未知原名、重复映射、最终重名及与宿主同一作用域的绑定冲突。不得按名称或相同的类型自动合并槽位。

## 4. 与分配器类型推导的边界

[运行时依赖类型](../../../../docs/type/runtime-dependent-type.md)中已有 `Vec<T, .allocator = arena.ref>` 的简写示例。[接口风格](../../../../docs/style/api-and-modules.md)也展示了显式指定 `.A` 的形式。本文的示例保留 `.A`，便于独立验收子句复用。

建议单独验收通用推导规则。若显式提供的后续实参已有独立类型 `*B`，其形参域为 `*A`，则先用这份证据确定尚未给出的 `A`，再补缺省值。显式指定的 `A` 或类型已固定的身份与证据冲突时应拒绝。没有证据时正常使用默认值。推导出分配器类型不能替代提供具体实例。

手写和模板引入的子句必须产生一致的推导结果。两条路径都遵守[运行时替换与环境交付](../../../../docs/type/substitution-inference.md)。模板不会增加容器字段、改变 ABI、展开 normal-form 头或重新绑定清理责任。

## 5. 实现和验收

建议先在解析和 HIR 中保留模板声明、路径、显式应用与否、改名及来源位置。在宿主签名形成时建立新绑定并交给现有子句检查器。类型身份和一致性检查使用展开后的语义接口。诊断保留引入链，指出出错的实参、模板子句和冲突位置。按当前引入栈检测直接或间接循环，允许在独立位置重复使用同一模板。

跨包接口需要记录模板引用、定义环境依赖及展开后的公开签名。修改公开标签、默认值或约束时，重新检查受影响的宿主和调用者。仅重排内部实现且语义接口未变时，保持下游类型身份。缓存可复用稳定的接口描述，每次使用仍须建立独立绑定。

| 验收场景 | 预期观察 |
|---|---|
| 对同一声明分别手写和引入子句 | 对比公开签名、调用诊断、类型身份、错误行和环境交付计划。两版一致。 |
| 跨包导出并遮蔽 `DefaultAllocator` | 默认值仍引用模板定义处的声明。模板中的未解析名即使在宿主可见也报错。 |
| 顺序、特化和组合 | 覆盖第 3 节全部形式、跳过被覆写的默认值、引用尚未声明的后续形参失败、嵌套变参冲突，以及未使用的实例违反已固定约束。 |
| 两次改名及失败后恢复 | 同一签名引入两组绑定，检查标签和依赖域。拒绝旧标签、重名和循环，修正后重新检查成功。 |
| 真实 sysroot 下的 `Vec`、`append` 与 `Drop` | 默认和自定义分配器交叉组合。强制使用自定义分配器的目标扩容失败，检查返回 `AllocErr`、两个容器状态不变、各自恰好清理一次。拒绝跨实例身份替换。 |
| 修改依赖包的模板 | 分别改变默认值、约束和标签，使增量检查与全新检查结果一致。撤回修改后恢复。 |

## 6. 待决定的范围

1. **改名是否同步修改调用标签？** 建议同步修改。这样同一函数可以开放两组可选策略，也能直接写出等价的手写签名。代价是公开模板改名会影响调用者。
2. **是否在首版支持契约片段？** 建议先限于子句环境可检查的 `requires`。例如 `Vec.try_push` 与 `Vec.push` 的 `outcomes` 引用了 `self`、元素类型和分配器。复用这段契约需要显式声明并连接这些输入，按[函数契约](../../../../docs/functions/contracts-and-effects.md)检查每个宿主。后续可借鉴已有模板的上下文接口。首版不按同名捕获这些变量，也不自动生成 `try_*` 或错误交付包装。

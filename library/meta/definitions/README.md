# 受检定义构造

`structs.fl`、`enums.fl`、`newtypes.fl` 提供已接通编译器发布服务的具体类型构造器，在保持既有 `Build` 兼容的同时新增事务型 `TryBuild` / `TryBuildSymbol` / `TryBuildBits -> !BuildErr Type`，发布前原子校验保留名、重名字段/变体、编码长度与位宽约束，失败不污染编译器符号表。`common.fl` 集中定义 `BuildErr`、`AttributeSpec`、`ClauseSpec`、`ParamSpec`、`AssocItemSpec` 与 `ItemHandle`；`unions.fl`、`type_aliases.fl`（支持具体目标 `EvalType`）、`functions.fl`、`traits.fl`、`impls.fl`、`modules.fl` 定义其余程序项草稿与前置校验接口（对应项级发布 intrinsic 尚未接通时显式返回 `BuildErr`，不用占位成功伪装）。全部可变方法严格遵循 comptime `self` 值引用语义，不使用 `*self`、`.ref` 或 `.*`。结构反射接口及 `Type` 固有方法位于 `../reflection_impl/structure.fl`。

## 具体结构体和固有方法的发布

`StructBuilder.TryBuild` 支持 `.standard`、`.byte_packed` 和
`.custom_aligned(n)`。显式对齐是结构体的最小对齐，取可由 u32 表示的非零
二次幂。不支持的表示或无效对齐返回 `BuildErr.InvalidLayout`。
`Build` 使用同一校验，失败时产生编译错误。

`ImplBuilder.new_inherent(ty)` 可分批添加普通运行期方法。当前草稿内同名
方法返回 `BuildErr.DuplicateMethod`，与同一构造事务中较早发布的方法重名
返回 `BuildErr.ConflictingImpl`。失败的批次不添加任何方法，修正后可以
重新提交。主体不满足固有实现的包归属要求时返回 `BuildErr.OrphanViolation`。
与本次新建类型一起发布的实现跟随该类型，既有主体上的扩展只属于实例作用域。

方法默认使用包内可见性。`set_visibility(meta.Visibility.public)` 生成的方法
与源码公开函数一样接受返回来源检查，即使从未调用也要通过验证。当前构造器
尚不能声明具名返回来源，公开方法直接返回传入指针会产生 E7304。
非运行期阶段、模块私有可见性、未接通的子句、属性与代数效应行均在发布前
返回相应的 `BuildErr`。此接口尚不能发布 trait 实现或独立函数。

## Object 字段描述

`StructBuilder.from_object(fields, .name = .Generated) -> ?StructBuilder`
接受一个有序 Object，每个条目必须有字段名，且存储的值必须属于 Type 域。
合法输入返回草稿；无名条目或非 Type 值返回 null。空 Object 合法。

`draft.add_fields_from_object(fields) -> bool` 把同样的描述追加到现有草稿。
它先收集完整的名字／Type 列表，再修改草稿；结构不符时返回 false，草稿保持
原样。`?Type`、布尔值或包含 Type 的另一个 Object 都不会隐式解包为字段 Type。
输入仍是普通值快照，已保存的 builder 快照也不受后续追加影响。

同一描述也可用于有序插入和范围替换：

- `draft.insert_fields_from_object(index, fields) -> bool` 在指定位置插入。
- `draft.replace_fields_from_object(start, end, fields) -> bool` 替换半开区间
  `[start, end)`；空 Object 可删除该范围，空范围可插入多个字段。

它们先完整解析 Object，再同时准备名字和 Type 列表。负数、逆序、越界范围或
不合法描述返回 false，保留草稿及已有快照。合法空插入返回 true。字段顺序与
normal-form Type 身份保持不变；重复名字仍保留给 Build 拒绝，不作静默覆盖。

```flurry
struct Source { old: bool }

comptime fn Edited() -> Type {
    let draft = meta.StructBuilder.from_type(Source);
    let inserted = draft.insert_fields_from_object(1, {active: bool, count: u32});
    let replaced = draft.replace_fields_from_object(0, 1, {ready: bool});
    assumes inserted and replaced;
    draft.Build()
}
```

真实 sysroot 验收入口：
`python3 -B development/library_check.py --stage sysroot-object-struct-builder`。
它同时检查插入、替换、删除、拒绝后的草稿、快照隔离及生成类型的 runtime 使用。

```flurry
comptime fn Record() -> Type {
    let fields: Object = {enabled: bool, count: u32};
    let draft = meta.StructBuilder.from_object(fields, .name = .Record) match {
        value? => value,
        null => return bool,
    };
    draft.Build()
}

typealias RecordType = Record();
```

读取按条目索引进行，保留字段顺序、重复名以及完整 Type 身份，不使用“最后同名
条目”的 `get` 语义，也不展开 normal-form 头。重复名与不合法存储类型仍由
`Build()` 的受检发布拒绝；from_object 成功只说明字段描述形状有效，不代表已
发布合法定义。底层错误和预算耗尽继续传播，不转换成 false 或 null。

描述预处理可以复用 Object 的 `filter`、`flat_map` 和 `fold`：例如先保留具名
Type 条目，再按策略展开字段，最后交给 from_object 和 Build。回调接收单条目
Object，保留其值域与重复键；筛选成功不会绕过发布时的重名和存储合法性检查。
见 [Object 遍历接口](../data/README.md#object-逐条遍历与变换)及
`development/examples/sysroot-object-traversal.fl`。

这是已有具体 struct 发布路径的普通库组合，不支持字段默认表达式、泛型子句、
函数体或 trait／impl 的生成。贯通示例在
`development/examples/sysroot-object-struct-builder.fl`：从 Object 生成 Type，
反射校验后构造 runtime 值并执行 native 测试。

## 泛型函数中的定义描述数据

定义描述可以先保存在普通 struct、enum、可选值或嵌套 List 中，不必为了携带
Type 而改用类型列表。显式 comptime Type 参数经过描述函数后仍保留调用者的
绑定身份；它既不会提前变成具体类型，也不会因装进聚合值而丢失依赖。

```flurry
struct Descriptor { kind: Type }

comptime fn describe(T: Type) -> meta.List<Descriptor> {
    [Descriptor {kind: T}]
}

fn preserve(comptime T: Type,
    comptime .schema: meta.List<Descriptor> = defer describe(T), value: T) -> T
{
    value
}
```

调用 `preserve(u32, 23)` 时，schema 按普通默认实参规则生成，随实例化固定，
不会成为 runtime 数据。完整 sysroot 示例为
`development/examples/sysroot-scoped-descriptors.fl`。这提供泛型描述数据的
传递能力；尚不意味着 StructBuilder 已能发布带泛型子句的定义。

编译器内部的 `assemble_struct_definition` 与 `DefinitionBatch` 已有普通 HIR
泛型发布路径：子句参数使用独立声明身份，字段通过 `ResolvedClauseParam`
引用它们，整个候选经过普通 elaboration 后才提交。生成字段的默认值同样在
定义端检查；不能把只适用于 bool 的默认值当作任意 T 的默认值。失败保留草稿
和既有包，修复草稿后可以重试。对应行为由
`compiler/elaboration/tests/definitions.rs` 的泛型发布用例验证。

这与公开 `Build() -> Type` 是两层接口。当前 VM 的具体 struct／enum／newtype
请求不携带泛型绑定、形成子句或正文；不能删除其“无参数”检查就宣称支持泛型
定义。后续公开声明构造能力需要把绑定、表达式及其解析证据交给上述普通发布链，
并保留候选检查与提交边界，而不是在具体字段 Type 中塞入未绑定变量。此接口
尚未接入 Flurry 库；内部发布验证不代表用户已经能生成泛型声明。


Type 参数也可供 requires 中的描述函数调用使用，例如先声明
`pure comptime fn Layout<fields: meta.List<Descriptor>> -> Type { bool }`，
再约束 `Layout<describe(T)> == Layout<[Descriptor {kind: T}]>`。
这里比较的是两个 Type；描述数据只是构造 Type 的输入，不会把程序状态命题
交给 PTC。不同描述实参也不能反过来证明不透明工厂的结果不等。

## Object 描述的 enum 具名 payload

`EnumBuilder` 与 `StructBuilder` 共享有序字段描述解析，不需要为 enum 手工
维护名字／Type 两份列表：

- `add_named_from_object(name, fields, .group = []) -> bool` 追加一个具名 variant。
- `insert_named_from_object(index, name, fields, .group = []) -> bool` 在声明顺序位置插入。
- `replace_named_from_object(index, name, fields, .group = []) -> bool` 替换指定 variant。

```flurry
comptime fn EventType() -> Type {
    let draft = meta.EnumBuilder.new(.name = .Event);
    draft.add_group(.net);
    let accepted = draft.add_named_from_object(.packet,
        {ready: bool, count: u32}, .group = [.net]);
    assumes accepted;
    draft.Build()
}

typealias Event = EventType();
```

所有条目必须具名且值属于 Type 域。位置项、普通值和 `?Type` 值返回 false；
非法插入／替换位置也返回 false。解析和范围检查在修改草稿前完成，失败保留
原有 variant、payload 和分组，允许随后修复；已经保存的草稿快照不受影响。
空 Object 生成空的 **named** payload，不自动改为 unit variant。

描述保留字段顺序、重复名字和 normal-form Type 身份。成功返回只表示草稿
编辑完成；Build 仍检查重复字段、分组路径和 runtime 存储合法性。不会自动
创建 `.group` 指定的分组，也不把发布错误或预算耗尽改成 false。
共享解析位于 `definitions/fields.fl`，没有另加原始 builtin 访问或编译器特判。

真实 sysroot 示例：`development/examples/sysroot-object-enum-builder.fl`。
运行 `python3 -B development/library_check.py --stage sysroot-object-enum-builder`
可检查生成类型的构造、空 named payload 和带分组的 pattern matching。

## 读回并重建 Symbol 编码

`Type.enum_symbol_values() -> List<Symbol>` 返回显式声明的 Symbol 编码，
顺序与 `enum_variant_paths()` 的叶变体顺序一致。分组不占据编码条目。
同一操作也通过 `meta.enum_symbol_values(subject)` 导出。

```flurry
comptime fn Mirrored() -> Type {
    let draft = meta.EnumBuilder.from_type(Message, .name = .Mirrored);
    draft.BuildSymbol(Message.enum_symbol_values())
}
```

这里生成新的 nominal 类型身份，并经普通 builder 发布检查保留原有 wire codes。
`from_type` 负责结构，`BuildSymbol` 显式选择编码；普通 `Build` 的行为不变。
普通枚举、固定 bit 编码枚举及非枚举 Type 没有 Symbol 编码，此查询会拒绝它们，
不会从变体名、声明序号或不透明 Type 函数体猜测编码。

真实 sysroot 示例在 `development/examples/sysroot-symbol-enum.fl`，涵盖分组路径、
不同于变体名的编码、独立生成类型身份，以及重建后 runtime 模式匹配。

## 读回并重建固定 bit 编码

以下 Type 方法及同名 `meta` 自由函数读取显式固定编码：

- `enum_bit_width() -> Integer`：整段表示的位宽。
- `enum_bit_base_type() -> ?Type`：声明的基础整数类型；仅声明位宽时返回 null，
  不根据位宽猜测 u32、u64 等类型，也不推导其对齐。
- `enum_bit_masks() -> List<Integer>`：各叶变体的固定位掩码。
- `enum_bit_values() -> List<Integer>`：各叶变体的固定值。
- `enum_bit_offsets() -> List<List<Integer>>`：各叶变体的字段起始位，内层按字段
  声明顺序排列，偏移从最低位计数；无载荷的变体得到空列表。

掩码与固定值是非负任意精度 Integer，超过 128 位仍完整保留。各列表与
`enum_variant_paths()` 的顺序一致；查询不赋予原始位到枚举的构造权限。
普通枚举、Symbol 编码枚举及非枚举 Type 会被拒绝。

```flurry
comptime fn MirroredInstruction() -> Type {
    let draft = meta.EnumBuilder.from_type(Instruction, .name = .MirroredInstruction);
    draft.BuildBits(Instruction.enum_bit_width(),
        Instruction.enum_bit_masks(), Instruction.enum_bit_values(),
        Instruction.enum_bit_offsets(), .base_type = Instruction.enum_bit_base_type())
}
```

`BuildBits` 继续检查表示分区、载荷类型、重叠和基础类型约束，反射不会绕过发布。
真实 sysroot 验收：`python3 -B development/library_check.py --stage sysroot-fixed-enum`。


## 具体 newtype

`meta.NewtypeBuilder.new(representation: Type, .name: Symbol = .Generated)`
创建普通 comptime 草稿；`set_representation(self, representation)` 使用值引用更新草稿，
已经保存的快照不变。`Build(self) -> Type` 每次发布新的 nominal 身份，并保留精确的
表示类型；不展开 normal-form 头，不继承表示类型的字段、方法或 trait。

```flurry
comptime fn Flag() -> Type {
    let draft = meta.NewtypeBuilder.new(bool, .name = .GeneratedFlag);
    draft.Build()
}

typealias Enabled = Flag();

fn enabled() -> bool {
    let value = true.as(Enabled);
    value.as(bool)
}
```

新类型通过显式 cast 与其直接表示转换；不能隐式当作 bool 使用，也不会与另一次
`Build` 得到的类型相等。包装 Type 本身可以用于 comptime，不代表允许在 runtime
存储 Type 值。

构造请求经过统一身份分配、formation admission 和有限表示检查。失败不发布
半成品，struct、enum、newtype 共用表示依赖图，按值循环拒绝，指针间接循环合法。
此事务不承诺回滚构造参数求值或任意宿主副作用。

真实 sysroot 示例：`development/examples/sysroot-newtype-builder.fl`。
验收入口：`python3 -B development/library_check.py --stage sysroot-newtype-builder`。
`NewtypeBuilder.from_type(subject, .name = .Generated)` 检查已经应用的 newtype，
复制其直接表示类型。支持源码泛型实例与刚刚 Build 的类型；嵌套 newtype 保留
一层表示边，不递归拆包装。新草稿不会复制 formation 子句、属性、方法或 trait。

当前只支持构造具体表示类型；生成泛型／捕获子句和属性描述仍未交付。

已发布的 builder 类型支持 runtime 与 comptime 的直接表示转换；泛型转换端点中的
关联 Type 在 invocation 中观察并保留，包装与拆包不展开名义身份。当前 cast 目标
可以引用已静态观察到的局部 Type 值，但不能引用尚需 invocation 产生的局部类型
（例如 `let Generated = draft.Build(); value.as(Generated)`）；该路径的动态类型
elaboration 尚未接通。上述示例先通过顶层 `typealias` 发布类型。

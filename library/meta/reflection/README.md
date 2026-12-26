# 受检反射

`structure.fl`、`members.fl`、`struct_init.fl` 与 `items.fl` 共同提供 Flurry 的受检编译期反射能力。通过真实 sysroot 加载 `meta` 后，可以直接在命名类型、泛型应用或局部 `Type` 值上调用固有反射方法。已知结果域为 `Type` 的条件、`match`、代码块和调用表达式也可以作为接收者，例如 `(if flag { left } else { right }).struct_field_names()`。接收者照常求值一次，不为选择反射方法提前执行；若执行接收者时返回，则跳过反射调用。

## Proof-Carrying 成员句柄与 `StructInit<S>`

`members.fl` 提供由私有 `Seal` 封印、用户无法伪造的成员证明句柄（同时在 `meta`、`meta.reflection`、`meta.structs`、`meta.enums` 导出）：

| 类型 / 入口 | 职责与核心方法 |
| --- | --- |
| `FieldOf<S>` | 结构体或匿名记录 `S` 的单个字段句柄。编译期元信息查询（`Owner()`、`Type()`、`name()`、`index()`、`vis()`、`span()`、`byte_offset()`、`attrs()`、`attr(key, T)`、`default_entry()`）始终安全；投影方法 `get(comptime self, value: S) -> defer self.Type()`、`ptr(comptime self, base: *S) -> &base *defer self.Type()`、`read_unaligned`、`write_unaligned`、`with_ref` 在调用者实例化点静态校验可见性、union 安全、对齐、`packed.byte`/`packed.bit` 限制与 volatile 规则。 |
| `VariantOf<E>` | 枚举 `E` 的单个分支句柄，提供 `Owner()`、`index()`、`name()`、`path()`、`kind()`、`attrs()`、`attr(key, T)`、`span()`、`fields() -> List<VariantFieldOf<E>>`、`symbol_code()`、`bit_layout() -> ?VariantBitLayout`，以及 `is_active`、`comptime_is_active`、`construct`、`comptime_construct`。 |
| `VariantFieldOf<E>` | 枚举 `E` 某一分支载荷字段句柄，提供 `Owner()`、`Type()`、`variant_index()`、`index()`、`name()`、`span()`，以及受检指针投影 `ptr(comptime self, base: *E) -> &base ?*defer self.Type()` 与规格观测 `observe_ptr`。 |
| `VariantBitLayout` | 固定位宽 / 模式编码枚举分支的位布局元数据（`width()`、`BaseType()`、`mask()`、`value()`、`offsets()`）。 |
| `Type.fields(.include_private: bool = false, implicit __caller__: Context) -> List<FieldOf<self>>` | 按声明顺序枚举 `FieldOf<self>`。默认只返回在调用上下文 `__caller__` 下可见的字段；传 `.include_private = true` 时可枚举全部字段用于元信息观测，但对私有字段的值/指针投影仍在实例化点强制校验调用者可见性。 |
| `Type.field(name: Symbol, .include_private: bool = false, implicit __caller__: Context) -> ?FieldOf<self>` | 按声明字段名查找单个 `FieldOf<self>` 句柄，遵循与 `fields(...)` 相同的可见性契约。 |
| `Type.variants() -> List<VariantOf<self>>` / `Type.variant(name: Symbol) -> ?VariantOf<self>` | 按声明顺序枚举或按名称查找枚举分支的 `VariantOf<self>` 句柄（统一携带普通 / Symbol / 固定位宽编码元数据）。 |
| `StructInit<S>` | 定义于 `struct_init.fl`，用于异常安全的增量、乱序结构体初始化：提供 `new()`、`put(*self, comptime f: FieldOf<S>, value: defer f.Type())`、`has(*self, comptime f: FieldOf<S>)`、`is_complete(*self)`、`mask_u64(*self)`、`finish(self) -> ?S`、`unsafe finish_unchecked(self) -> S`。自动感知 `packed.byte` 对齐约束（对齐 > 1 的字段走 `read_unaligned`/`write_unaligned`）；未调用 `finish()` 或提前 `!` 返回时，`Drop` 按**声明逆序**自动销毁所有已初始化字段。 |
| `InPlaceStructInit<S>` | 定义于 `struct_init.fl`（并在 `meta`、`meta.reflection`、`meta.structs` 导出），面向调用方提供的 `*MaybeUninit<S>` 槽位（如 `Vec<T>` 预留区或栈槽）的非拥有型零拷贝原地初始化 RAII 守卫：提供 `new(dst: *MaybeUninit<S>) -> &dst Self`、`put`、`has`、`is_complete`、`mask_u64`、`commit(self) -> ?void`、`unsafe commit_unchecked(self) -> void`；提前 `!` 返回或未 `commit()` 离开作用域时，`Drop` 按**声明逆序**销毁已初始化字段。 |
| `TupleInit<.Es = Es>` | 定义于 `struct_init.fl`（并在 `meta`、`meta.reflection` 导出），用于异常安全的增量、乱序元组初始化：提供 `new()`、`put(*self, comptime idx: usize, value)`、`has`、`is_complete`、`mask_u64`、`finish(self) -> ?Tuple<.Es = Es>`、`unsafe finish_unchecked(self)`；提前退出时 `Drop` 按逆序销毁已初始化元素。 |
| `VariantInit<E, V_IDX>` | 定义于 `struct_init.fl`（并在 `meta`、`meta.reflection`、`meta.enums` 导出），基于 `TupleInit` 封装枚举第 `V_IDX` 个分支载荷的增量、乱序初始化：提供 `new()`、`put(*self, comptime vf: VariantFieldOf<E>, value)`、`put_index`、`has`、`has_index`、`is_complete`、`mask_u64`、`finish(self) -> ?E`、`unsafe finish_unchecked(self) -> E`；提前退出时按声明逆序销毁已初始化载荷字段。 |

### `packed.byte` / `packed.bit` 对齐安全

- 对 `packed.byte` 结构体中对齐要求 > 1 字节的字段，直接调用 `FieldOf.ptr` 会在实例化点被静态拒绝；应使用 `read_unaligned`、`write_unaligned` 或安全封装 `with_ref`（对未对齐字段自动经临时槽中转，对齐字段直接透传 `ptr`）。
- 对 `packed.bit` 结构体字段，因不存在字节地址，`ptr`、`read_unaligned`、`write_unaligned` 均会被静态拒绝。

## 基础 `Type` 反射方法

| 方法 | 返回值 |
| --- | --- |
| `NewtypeRepresentation()` | newtype 的直接表示 `Type` |
| `struct_fields()` | 声明顺序的具名 Type 条目 `Object` |
| `enum_variant_fields()` | 每个 variant 的字段描述 `List<Object>` |
| `struct_field_names()` | 声明顺序的 `List<Symbol>` |
| `struct_field_types()` | 对应的 `List<Type>` |
| `struct_field_attributes()` | 每个结构体字段合并冻结后的属性 `List<Object>` |
| `enum_group_paths()` | 分组路径的 `List<List<Symbol>>` |
| `enum_variant_paths()` | variant 路径的 `List<List<Symbol>>` |
| `enum_variant_shapes()` | `.unit`、`.tuple`、`.named` 等分支形状的 `List<Symbol>` |
| `enum_variant_field_names()` | 每个 variant 的具名字段列表 |
| `enum_variant_field_types()` | 每个 variant 的字段 Type 列表 |
| `enum_variant_attributes()` | 每个 enum variant 合并冻结后的属性 `List<Object>` |

```flurry
struct Row { active: bool, count: u8 }
struct Column where T { first: T, second: T }

comptime fn Columns(subject: Type) -> Type {
    let names = subject.struct_field_names();
    let fields = subject.struct_field_types().map(|field| Column<field>);
    var builder = meta.StructBuilder.new(.name = .Columns);
    builder.add_fields(names, fields) match {
        _! => builder.Build(),
        error _ => meta.compilation.err("failed to add reflected fields"),
    }
}

typealias Storage = Columns(Row);
```

struct 与 enum 操作分别检查接收者的结构种类。路径由 `Symbol` 片段组成，索引只表示逻辑声明顺序，不是 discriminant 或存储编码。泛型参数在应用后代入，字段中已有的 normal-form 头保留；元信息反射本身不授予私有字段访问或绕过布局约束的权限。这些方法不提供字段默认代码、属性、方法体或协议实现的复制能力。

`meta.struct_field_names(subject)` 等既有自由函数继续由此模块导出，复用同一集中绑定和编译器检查。builder 的 `from_type` 使用 `Type` 方法，不再承载反射接口的定义。构造完成的新 `Type` 可使用同样的方法观察。

## 有序字段描述

`subject.struct_fields()` 将字段名与对应 `Type` 组成一个有序 `Object`。`subject.enum_variant_fields()` 按 `enum_variant_paths()` 的顺序返回描述列表：unit 分支为空 `Object`，tuple 分支使用无名条目，named 分支保留字段名。空的 tuple/named 分支也会产生空 `Object`，分支形状仍须从 `enum_variant_shapes()` 取得，不能仅靠字段描述区分。

```flurry
struct Source { item: u32, ready: bool }

comptime fn Selected() -> Type {
    let fields = Source.struct_fields();
    let selected = fields.filter(|entry| entry.key(0) matches .item?);
    let draft = meta.StructBuilder.from_object(
        selected.concat({ active: bool }), .name = .Selected) match {
        value! => value,
        error _ => return bool,
    };
    draft.Build()
}
```

条目值是原始 `Type` 值，不是类型名字符串；泛型替换后的类型和不透明 normal-form 头保持原身份。接收者只求值一次。返回描述是普通 comptime 值，后续编辑不会改变源声明或已保存的描述。它们不复制默认代码、属性、可见性、存储编码或方法，也不授予访问源字段的权限；新定义仍经过 builder 的发布检查。

## newtype 的显式表示观察

`subject.NewtypeRepresentation()` 返回已完成 newtype 实例的直接表示类型。formation 契约在观察前检查，参数按实例代入；例如 `Wrapper<bool>` 的表示是 `bool`，而 `Wrapper<Other>` 的表示是 `Other`，不继续展开 `Other`。普通 struct、enum、primitive 和 opaque normal-form 头不能冒充 newtype。

返回值是 `Type` 元数据，可以描述 runtime 指针，不会因此在 comptime 中创建指针值。观察不改变类型身份、成员查找或 trait 证据。`NewtypeBuilder.from_type` 使用这一接口复制表示，随后 `Build` 发布新身份。

## 结构化反射与属性解码

- `target'attribute` 返回目标声明经由 attribute merge 后冻结的 `Object`（无属性或非定义值返回空 `{}`；属性仍在求值期间发生环引用或目标未完成时诊断拒绝）。
- `attributes_of(subject)` 与 `get_attribute(subject, key)`（以及 `Type.attributes()` / `Type.attribute(key)`）按合并后顺序返回只读 `AttributeInfo`。
- `Object.decode_attrs(self, comptime Schema: Type, .domain_prefix: ?str = null, implicit __src__: SourceSpan) -> Schema` 将合并后的属性 `Object` 解码为声明式 `Schema` 结构体：自动对缺省字段应用默认值，并在 `domain_prefix` 作用域内对未知/拼写错误键、缺失必填键及值类型不匹配以调用点 `__src__` 报错。
- `Type.packed_mode(self) -> ?Symbol` 查询合并后的紧凑布局模式：仅读取 `__flurry_packed_mode`（`.byte` 或 `.bit`），无旧 `.packed` 裸键回退；`is_packed()`、`is_byte_packed()`、`is_bit_packed()`、`explicit_align()`（`__flurry_align`）、`stable_since()`（`__flurry_stable_since`）、`is_zst()`、`has_padding()`、`repr_of()`（`TypeRepr`）与 `EnumBitBaseType()` 均定义在 `impl Type`。
- 结构化反射拆分在 `structure.fl` 与 `items.fl` 中：
  - `structure.fl` 提供 `reflect_struct`（`StructInfo`）、`reflect_record`（匿名记录 `Ps` 的 `RecordInfo`）、统一的 `reflect_enum`（自动检测 `EnumEncoding` 并填充普通 / `symbol_enum` / `fixed_bits` 的完整编码元数据；保留 `reflect_symbol_enum` / `reflect_bits_enum` 专用入口）、`reflect_newtype`（`NewtypeInfo`）、`attributes_of` / `get_attribute`（`AttributeInfo`，含 `entry_object()`）。
  - `items.fl` 提供真实的 `reflect_union`（通过编译器 intrinsic 读取 C-ABI union 的字段名、字段类型、span、属性与 `is_c_abi`）、`reflect_tuple`（`TupleInfo.len()`）、`reflect_function`（`FunctionInfo`），以及 `UnionInfo`/`TupleInfo`/`TraitInfo`/`ImplInfo`/`ModuleInfo`/`ClauseInfo` 描述类型与对应入口（已移除早期永远返回空列表的占位 `reflect_impls_of`）。
- `Object.{is_empty, has_key, keys, merged}` 保留异构值域与未命名位置项，`merged` 对重复 `Symbol` 键按最后一次出现保留条目。
- `Symbol.{byte_length, byte}` 提供 comptime UTF-8 字节观测。

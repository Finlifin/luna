# 受检定义构造（`meta.definitions`）

`meta.definitions` 提供编译期受检定义构造器与结构化规格描述符。所有草稿均为普通 `comptime` 值，遵循双轨一致接口：

- **纯流式链式构造（`with_*`）**：返回更新后的草稿副本，不修改接收者，支持声明式 `...props: Object` 属性块。
- **原地值引用变更（`set_*`、`add_*`、`insert_*`、`replace_*`、`remove_*`）**：遵循 comptime `self` 值引用语义（无 `*self`、`.ref` 或 `.*`），既保存快照隔离，又将所有索引、范围、重名及非法描述错误统一编码为 `!BuildErr`（不再使用裸 `bool` 错误码）。

## 共享规格与错误契约（`common.fl` / `fields.fl`）

- **`BuildErr`**：所有构造、校验与编辑操作共享的事务型错误枚举（`PascalCaseErr` + `PascalCase` 变体），涵盖：
  - 结构与编辑校验：`DuplicateField`、`DuplicateVariant`、`DuplicateMethod`、`IndexOutOfBounds`、`InvalidRange`、`InvalidName`、`ReservedName`、`InvalidFieldSpec`、`MismatchedLength`、`EmptyStruct`、`EmptyUnion`；
  - 布局与编码：`InvalidLayout`、`CycleByValue`、`InvalidSymbolCode`、`BitWidthMismatch`；
  - 发布与阶段边界：`InvalidVisibility`、`OrphanViolation`、`InvalidStage`、`UnresolvedClause`、`InvalidAttribute`、`ConflictingImpl`、`AlreadyPublished`、`InvalidReachParam`、`UnsupportedDeclaration`、`Unsupported`。
- **`FieldSpec`**：具名结构体/联合体字段规格（`FieldSpec.new(name, field_type, .vis = Visibility.public)`），由 `StructBuilder.field` / `remove_field` 与 `UnionBuilder.remove_field` 返回。
- **`ParamSpec` / `AssocItemSpec` / `AttributeSpec` / `ClauseSpec` / `ItemHandle`**：函数参数、关联项、属性、子句与已发布非类型程序项句柄。`ParamSpec` 与 `AssocItemSpec` 的字段布局同时对接编译器 VM。
- **`build_err_message(err, context)`**：将 `BuildErr` 格式化为清晰诊断文案，供各构造器的 `.Build()` 调用 `meta.compilation.err(...)` 时使用。

## 声明式 `StructBuilder`（`structs.fl`）

`StructBuilder.new` 同时支持位置命名 `StructBuilder.new(.Point)`、命名默认参数 `StructBuilder.new(.name = .Point)` 以及无参默认名 `StructBuilder.new()`（`.Generated`）。

```flurry
comptime fn MakePoint() -> Type {
    meta.StructBuilder.new(.Point)
        .with_fields { x: f64, y: f64 }
        .TryBuild()! { _ => meta.compilation.err("failed to build Point") }
}

-- 或直接由 `.Build()` 在校验失败时调用 `meta.compilation.err(...)`：
comptime fn MakePackedPair() -> Type {
    meta.StructBuilder.new(.PackedPair)
        .with_fields { tag: u8, payload: u32 }
        .with_repr(meta.TypeRepr.byte_packed)
        .Build()
}
```

- `with_fields(self, ...props: Object) -> Self`：声明式追加具名 `Type` 字段；若输入含位置项或非 `Type` 值，则在草稿中锁存 `BuildErr.InvalidFieldSpec`，由 `TryBuild()` / `Build()` 原子拒绝，绝不静默丢弃。
- `try_with_fields(self, ...props: Object) -> !BuildErr Self`：立即返回 `!BuildErr Self` 的声明式变体。
- `from_object(fields: Object, .name: Symbol = .Generated) -> !BuildErr Self`：从有序 `Object` 构造草稿，非法描述返回 `BuildErr.InvalidFieldSpec`。
- 索引/范围/批量编辑方法全部返回 `!BuildErr` 且原子保持失败前草稿不变：
  - `insert_field(index, name, field_type, .vis = Visibility.public) -> !BuildErr void`
  - `replace_field(index, name, field_type, .vis = Visibility.public) -> !BuildErr void`
  - `remove_field(index) -> !BuildErr FieldSpec`
  - `add_fields(names, types) -> !BuildErr void` / `replace_fields(start, end, names, types) -> !BuildErr void`
  - `add_fields_from_object` / `insert_fields_from_object` / `replace_fields_from_object -> !BuildErr void`
- `TryBuild() -> !BuildErr Type` 支持 `.standard`、`.byte_packed` 与 `.custom_aligned(n)`（u32 范围内的非零二次幂）；`.Build() -> Type` 复用同一校验并在失败时通过 `meta.compilation.err(...)` 终止。

## `VariantSpec` 与 `EnumBuilder`（`enums.fl`）

`VariantSpec` 提供强类型变体构造：

- `VariantSpec.unit(name: Symbol, .group: List<Symbol> = []) -> VariantSpec`
- `VariantSpec.tuple(name: Symbol, types: List<Type>, .group: List<Symbol> = []) -> VariantSpec`
- `VariantSpec.named(name: Symbol, .group: List<Symbol> = [], ...props: Object) -> VariantSpec`（配套 `try_named`、`named_lists`、`in_group` 与流式 `.with_fields { ... }`）

```flurry
comptime fn MakeMessage() -> Type {
    meta.EnumBuilder.new(.Message)
        .with_variants(
            VariantSpec.unit(.idle),
            VariantSpec.tuple(.code, [u32]),
            VariantSpec.named(.rec).with_fields { ok: bool, count: u32 },
        )
        .Build()
}
```

- `EnumBuilder` 已移除旧版丢弃输入的占位方法（`add_pattern_variant`、`add_expr_variant`、`add_sub_enum`），仅保留与编译器发布服务一一对应的变体形态（`unit`、`tuple`、`named`/`struct`）。
- 所有编辑方法均升级为 `!BuildErr`：
  - `insert_variant` / `replace_variant -> !BuildErr void`、`remove_variant -> !BuildErr VariantSpec`
  - `insert_unit` / `insert_tuple` / `insert_named` / `replace_unit` / `replace_tuple` / `replace_named -> !BuildErr void`
  - `add_named_from_object` / `insert_named_from_object` / `replace_named_from_object -> !BuildErr void`
  - `add_variants` / `replace_variants -> !BuildErr void`
  - `insert_group` / `replace_group` / `add_groups` / `replace_groups -> !BuildErr void`、`remove_group -> !BuildErr List<Symbol>`
- `TryBuild` / `TryBuildSymbol` / `TryBuildBits -> !BuildErr Type` 在发布前原子校验名称、重名路径、字段与编码约束，并将 `.named` 规范化为编译器 VM 要求的 `"struct"` 形态；`Build` / `BuildSymbol` / `BuildBits -> Type` 统一经由对应的 `TryBuild*` 并在失败时调用 `meta.compilation.err(...)`。

## 其余程序项构造器与编译器发布边界

所有程序项构造器将**结构化编译器发布**与**展示用文本渲染（`to_source`）**清晰分离：`to_source()` 仅用于生成规范 Flurry 展示源码（使用 `++` 与小型辅助函数），实际发布均直接传递结构化描述符给编译器绑定；未支持的子句、属性或选项显式返回 `BuildErr`，不静默忽略。

| 构造器 | 文件 | 声明式 / 流式支持 | 编译器已接通发布入口 | 当前边界（显式返 `BuildErr`） |
|---|---|---|---|---|
| `StructBuilder` | `structs.fl` | `with_fields { ... }`、`with_*` | `TryBuild` / `Build` (`BuildStructWithLayout`) | 暂不支持泛型子句（`UnresolvedClause`）、非标准/非 packed/非 u32 对齐 `TypeRepr`（`InvalidLayout`） |
| `EnumBuilder` | `enums.fl` | `VariantSpec`、`with_variants`、`with_*` | `TryBuild*` / `Build*` (`BuildEnum` / `BuildSymbolEnum` / `BuildBitsEnum`) | 暂不支持泛型子句（`UnresolvedClause`）；`BuildEnum` 将变体名折叠至叶段 |
| `UnionBuilder` | `unions.fl` | `with_fields { ... }`、`with_*`、`!BuildErr` 字段编辑 | `TryBuild` / `Build` (`BuildUnion`) | 必须非空（`EmptyUnion`）；暂不支持子句（`UnresolvedClause`）与属性（`InvalidAttribute`） |
| `NewtypeBuilder` | `newtypes.fl` | `with_*` | `TryBuild` / `Build` (`BuildNewtype`) | 暂不支持子句、属性及非透明 ABI（`Unsupported`） |
| `FunctionBuilder` | `functions.fl` | `with_params { ... }`、`with_*`、`!BuildErr` 参数编辑 | `FnType` (`abi_fn_type`)、`publish` (`TryBuildFunction`) | 暂不支持模块私有可见性、子句、属性及代数效应行 |
| `ImplBuilder` | `impls.fl` | `with_assoc_types { ... }`、`with_*`、`!BuildErr` 方法编辑 | `publish` (`TryBuildImpl` / `TryBuildTraitImpl`) | 遵守孤儿规则（`OrphanViolation`）与冲突检测（`ConflictingImpl`）；暂不支持子句与属性 |
| `TraitBuilder` | `traits.fl` | `with_assoc_type` / `with_assoc_const` / `with_method`、`!BuildErr` 编辑 | `TryBuild` / `Build` (`BuildTrait`) | 暂不支持子句（`UnresolvedClause`）与属性（`InvalidAttribute`） |
| `TypeAliasBuilder` | `type_aliases.fl` | `with_target`、`with_*` | `EvalType`、`publish` (`TryBuildTypeAlias`) | 必须设置目标（`InvalidLayout`）；暂不支持子句、属性与模块私有可见性 |
| `ModuleBuilder` | `modules.fl` | `with_item` / `with_submodule`、`!BuildErr` 移除 | `publish` (`TryBuildModule`) | 暂不支持属性与模块私有可见性 |

# Trait、两相协议、一致性、代数效应与元编程接口手册

本手册整理 Flurry 在接口抽象层面的独有机制与精确契约，帮助设计高组合性、零冲突、强可扩展的库接口。

---

## 1. 先复用再发明：Tier 1 标准协议 & Tier 2 `ecosystem/` 清单

设计任何对外类型或包前，先对照下面两张表，避免造孤岛包。

### 1.1 Tier 1 标准协议检查表（`builtin` / `std`）
- **值语义与诊断**：`Clone`、`Copy`、`Eq`、`Ord`、`TotalOrd`、`Hash`、`Default`、`Debug`、`Display`（支持合并派生 `derive Clone, Copy, Eq, Debug for MyType;`）。
- **资源与空值**：`Drop`、`Linear`、`OptionCase`、`AsCell`、`Send`、`Sync`。
- **转换与字面量**：`From`、`Into`、`TryFrom`、`TryInto`、`AsRef`、`AsMut`、`FromStr`、`LiteralInto<.suffix, R>`。
- **集合与迭代**：`Iterator`（内联推送效应 `#emit_item<Item>`）、`IntoIterator`、`StepIterator`、`DoubleEndedIterator`、`ExactSizeIterator`、`Extend`、`FromIterator`、`Index`、`IndexMut`。
- **运算符与模式视图**：`Add`/`Sub`/`Mul`/`Div`/`Rem`/`Neg`/`Not`/`Concat`；`ListPatternView` + `StableListPatternView`、`RangePatternView`、`ConcatPatternView`、`MapPatternView`、`StructPatternView`（自定义 `case` 视图纯稳定时标 `^attrs.pattern.stable`）。
- **控制流与能力**：`HandleError<E, R>`、`HandleEffect`、`HandleCapturingEffect`、`Await`、`AsyncRuntime`、`std.runtime.StackPool`、`std.io.{Reader, Write, Writer, Seek}`、`builtin.fmt.ByteWriter`。

### 1.2 Tier 2 官方薄协议包对照（`ecosystem/`，27 个包）
开发具体实现包（Tier 3）时，凡命中以下领域，**优先依赖并实现对应 Tier 2 协议**：

| 领域 | 对应 `ecosystem/` 包 | 核心参数化契约示例 |
|---|---|---|
| 数据序列化 / 文本编码 / 压缩 / 校验 / Schema | `serialization`, `encoding`, `compression`, `validation`, `schema` | `Serialize<fmt>`, `Deserialize<fmt>`, `TextCodec<cs>`, `WireEncode<sc>`, `Compress<c>`, `Validate<p>`, `SchemaDescribe<s>` |
| 异步运行时 / 线协议 / HTTP / 数据库 / 可观测性 | `async_runtime`, `wire`, `http`, `database`, `telemetry` | `Executor`, `Reactor`, `Codec<proto>`, `HttpService`, `ToSql<d>`, `Log`/`Trace`/`Metric` effects |
| 摘要 / 密码 / 随机 / 日期时间 / CLI / 配置 | `digest`, `crypto`, `random`, `datetime`, `cli`, `config` | `Digest<alg>`, `Aead<alg>`, `ZeroizeOnDrop`, `RngCore`, `Calendar<sys>`, `FromArgs<style>`, `ConfigLoad<fmt>` |
| 数值代数 / 张量 / 色彩 / 媒体 / 扩展集合 | `numerics`, `tensor_protocol`, `color`, `media`, `collections_ext` | `Ring`/`Field`/`VectorSpace`, `TensorView`, `ColorSpace<sp>`, `ImageEncode<fmt>`, `GenerationalArena`/`SoaTable` |
| 正则 / 解析器 / Unicode / 测试 / FFI / 插件 ABI | `regex_protocol`, `parser_protocol`, `unicode_protocol`, `testing`, `ffi_bridge`, `plugin_abi` | `PatternCompile<f>`, `Parser<g>`, `Segmenter<b>`, `Arbitrary<s>`, `FfiMarshal<abi>`, `StableAbi` |

> **Tier 2 自身设计红线**：只放参数化 trait、双相/双轨 comptime 契约、薄 `effect`、`*Err`、纯值描述符与域前缀属性（禁止 `__flurry_*`），**严禁夹带具体引擎、大查表、OS 驱动或隐式全局分配**。

---

## 2. Comptime / Runtime 两相协议选型

| 场景 | 正确模式 | 关键细则 |
|---|---|---|
| **用户会直接调用同名方法**（如 `Eq`、`Hash`、`Ord`、`OptionalOps`、`Display`、`Serialize`） | **双轨 trait**：runtime `trait Foo` + `pure comptime trait ComptimeFoo` | 方法名保持**完全一致**（不加 `comptime_` 前缀）；`pure` 意为 **comptime-only**（非函数纯度）；comptime 方法用 `comptime fn` + `self` 值引用语义（无 `*self`），实现用 `comptime impl`；comptime 上下文无限定查找自动优先 `pure comptime trait` |
| **编译器协议，用户不直接调用方法**（如 `ListPatternView`、`VariadicCollector`、`LiteralInto`） | **单 trait 两相**：同一 trait 内用 `^attrs.comptime_phase` 标出 comptime 成员 | 分别用 `impl`（runtime 相）与 `comptime impl`（comptime 相）兑现；两相共享同一 coherence 与结构精度世界（最精确实现缺相直接报错，不静默回退粗精度实现） |

注意：**函数带 `comptime` 参数（如 `fn get(*self, comptime idx: usize)`）不自动改变 trait phase**；phase 归属只由 `^attrs.comptime_phase` 或 `pure comptime trait` 决定。

---

## 3. 一致性、孤儿规则、`newtype` 视角、`impl use` 与结构精度特化

### 3.1 有序本地身份孤儿规则与 `newtype` 视角
- 为**外部 trait** 写实现时，从外到内、从左到右扫描归一后的主体与 trait 显式实参：**必须在遇到任何自由量化变量前碰到本包名义头**。
  - `impl ExtTrait for Pair<LocalA, T> where T` ✅（先遇到 `LocalA`）
  - `impl ExtTrait for Pair<T, LocalB> where T` ❌（先遇到自由 `T`）
- 需为外部类型实现外部 trait 时，定义零开销 `newtype LocalView = ExtType;`，为 `LocalView` 实现 trait，由调用方以 `val.as(LocalView)` 显式切入视角。

### 3.2 `impl use` 拆分大型实现（兼顾可读性与 Stage 5 增量早停）
```flurry
-- src/codec_impl.fl（包私有具名实现，严禁加 pub）
impl:json_encode JsonEncode for MyRecord {
    fn encode_json(*self, out: *W) -> ![SerializeErr, W.as(ByteWriter).Err] void
    where
        W :- ByteWriter,
    {
        ...
    }
}

-- src/types.fl（在类型定义体内或定义模块显式挂载为规范实现）
pub struct MyRecord {
    id: u64,
    name: String,

    impl use codec_impl.json_encode;
}
```
要点：`impl use` 不引入词法名、不支持 `*`/`as`/`pub`、同一具名实现最多挂载一次、自动随类型规范导出，修改实现方法体不会扰动 `types.fl` 的头部哈希；路径遵循普通词法与前导 `.` 父级相对路径规则（`impl use submod.name;`，若子模块名被字段或局部项遮蔽则用前导 `.`，如 `impl use .submod.name;`；`@` 严格保留给宏系统）。（注：若在泛型运行时依赖结构体上遇到跨 CGU 链接符号缺口，暂保留同包普通 `impl`。）

### 3.3 结构精度特化（Precision 0 + Precision 1+）与重叠陷阱
- 结构精度按归一主体的**一致具体深度**计算：`T` = 0、`Vec<T>` = 1、`Pair<Vec<T>, U>` = 1（被 `U` 封顶）、`Pair<Vec<T>, Box<U>>` = 2。
- **典型模式**（源自 `packages/json_kit/src/codec.fl`）：
  - Precision 0 泛化 blanket 桥接：`impl JsonEncode for T where T, requires T :- Serialize<.json>, requires not Type.predicates.is_pointer(T) { ... }`
  - Precision 1+ 零开销特化：`impl JsonEncode for u64`、`impl JsonEncode for ?T`、`impl JsonEncode for Vec<T, ...>`。
- **常见冲突陷阱**：
  - `Pair<T, T>` 与 `Pair<A, B>` **精度相同**（重复变量不提高精度），会报重叠冲突。
  - 仅靠 `requires` 或精化谓词**不提高精度**；同精度两份实现必须能静态证明交集为空（如 `requires not Type.predicates.is_pointer(T)` 与指针特化，或 `requires not Type.predicates.is_error(T)`）。
- **关联泛型类型语法**：Flurry 无 `assoc Item<T>: Type`，一律用高阶类型族 `assoc Item: for<T: Type> Type;`（如 `BitVecUtil` 的 `assoc BitsResult: for<r: Range<Integer>> Type;`）。

---

## 4. 具名派生策略（`derive fn`）、反射与领域属性

1. **开放 `Symbol` 参数化协议不设全局默认派生**：协议包只定义 `pub trait Serialize where format: Symbol`，具体实现包提供具名且可参数化的 `derive fn`：
   ```flurry
   pub derive fn serialize_json(
       .wrap_key: ?str = null,
   ) for Serialize<.json>
   where
       requires Type.predicates.is_struct(Self) or Type.predicates.is_enum(Self),
   {
       ...
   }

   -- 用户侧清晰、可组合、无隐式魔法：
   derive Serialize<.json>.use(json_kit.serialize_json(.wrap_key = "data")) for User;
   ```
2. **领域属性规范**：在 `<pkg>.attrs` 中导出 `pure comptime fn` / `const` 返回**域前缀 plain key** 的 `meta.Object`（如 `{ serialization_rename: name }`、`{ serialization_skip: true }`），保证多层属性共存且不污染 `__flurry_*`。
3. **反射完备校验**：`derive fn` 使用 `meta.reflection.{struct_field_names, struct_field_types, struct_field_attributes, enum_variant_paths, enum_variant_shapes, enum_variant_field_names, enum_variant_field_types, type_name}` + `subject'attribute` + `inline for`，对不支持的目标类型或冲突属性立刻调用 `meta.compilation.err("...")` 给出精准编译期诊断。
4. **内部派生消去重复实现**：对于 10+ 个数值原语同构实现（如 `i8..i128`/`u8..u128`/`f32`/`f64`），可在模块内部定义私有 `derive fn` + `inline when` 批量派生（参考 `packages/json_kit/src/codec.fl:207-299`），避免复制粘贴 12 份几乎相同的 `impl`。

---

## 5. 代数效应、`direct_passing`、`HandleError` 与模板接口

### 5.1 效应设计铁律
- **分组按调用粒度组织**：`effect enum Settings { ^attrs.effects.direct_passing width() -> u32, ^attrs.effects.direct_passing height() -> u32 }` 允许下游只声明 `#Settings.width` 而无需依赖 `height`。
- **`direct_passing` 是语义契约，不是优化提示**：必须 0 参数、非 `async`；安装处理器时分支**立刻求值一次**（即使主体一次都不调用该效应），适合主题、配置、只读上下文句柄，不适合有按次副作用的操作。
- **区分错误与效应**：
  - 一次性失败中止与传播 → `!E T` + `HandleError`（`.use(handler)`）；
  - 可继续执行的请求/流式产出/依赖注入/挂起恢复 → `#effect`（`# { ... }`）。
  - 操作本身可能失败时，效应签名的结果 `Y` 可以是 `!IoErr usize`，由主体决定如何传播或处理该错误。
- **效应组合与兜底便利函数**：暴露 `#on_evict` / `#on_row` 等效应版核心方法的同时，提供在内部处理掉效应的零效应便捷入口（参考 `packages/lru_cache/src/lru.fl` 的 `put_with_evict` + `put`），让简单调用方无需写空 handler。
- **同步限定 continuation 栈池解耦**：使用有界栈池的同步协程允许调用方通过 `(work()# { ... }).use(pool.ref)` 注入任意 `std.runtime.StackPool`（如 `BoundedStackPool<slot_bytes>`），并在编译期提供 `require_bounded_stack_bytes(entry_fn, slot_bytes)` 守卫栈深。

### 5.2 `HandleError` 适配器与 `handles` 能力绑定
```flurry
pub struct JsonToAppErr {}

impl HandleError<JsonErr, !AppErr T> for JsonToAppErr where T {
    fn handle_error(*self, value: JsonErr) -> !AppErr T {
        error AppErr.Json(value)
    }
}

pub const json_to_app_err: JsonToAppErr = JsonToAppErr {}

-- 调用处可按能力注解显式声明并链式接入：
let err_adapter handles JsonErr = json_to_app_err;
let val = parse_json(src).use(err_adapter)!;
```
注意：`HandleError` 解析严格走 `builtin.HandleError` 协议（不鸭子类型）；单一处理器对象可同时实现多个 `HandleError<Ei, R>` 一次消去错误行中的多个错误类型。

### 5.3 签名复用与代码接入（`template fn` / `template test` / `open fn`）
- **仅统一签名与契约**（多实现共享参数/返回/`ensures`）：用无主体签名模板 `template fn bounded(value: u32, limit: u32) -> result: u32 where ensures result <= limit;` + `fn clamp use bounded { ... }`。
- **共享公共准备/夹具与显式上下文**：用 CMTT `template fn`（`quote lambda body: < ctx: *Ctx |- R >` + `~<body>`）或 `template test`（唯一锚定子句 `where body: < counter: *u32 |- void >`），把公开给正文的绑定严格限制在上下文接口中（绝不泄露模板私有局部变量；退出清理仍靠局部 RAII `Drop`，不靠 `~<body>` 之后的普通语句）。
- **包内封闭多分支分派**：对命令路由或 AST 节点分派，可用 `open fn`（声明公共签名 + 互斥穷尽的 `fn f(case .variant) -> R` 分支），注意文件顺序不提供优先级，分支必须互斥且穷尽。

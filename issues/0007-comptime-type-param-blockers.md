# Issue 0007: 常规 `comptime T: Type` 参数在泛型 NF、运行时依赖类型、Trait 约束与混用 `where` 时的编译器缺陷

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-11（同日已在 `505d92c4` 修复并完成库/包收尾落地）
- **基线提交**：`e75181aa` → `505d92c4` → `391d119b`（`dev`）
- **背景**：在将 sysroot（`builtin`、`meta`、`std`）及 `fast_num` / `json_kit` / `soa_kit` 中总是显式传入、无法从实参推导的 `where T: Type` 子句参数提升为常规 `comptime T: Type` 参数时，发现常规 `comptime T: Type` 参数与 `where T: Type` 在 elaboration、IIR 单态化及 LLVM codegen 之间仍存在 4 处能力不对等缺陷。

### 缺陷摘要（均已在 `505d92c4` 修复）

| # | 简述 | 触发阶段 | 状态 | 落地验证 |
|---:|---|---|---|---|
| 1 | 传入依赖外层泛型的中性 NF 类型表达式时，返回类型中的 `U` 未完成符号替换 | `fcu_elab` | **已修复** | `meta.Object.value(idx, T)` / `soa_kit` 直接调用 `raw_ptr(FieldType(T, field), slot)` |
| 2 | 传入运行时依赖类型（带 runtime hole）时，返回值的 `drop_ty` 残留未解洞 | `fcu_iir` / LLVM verify | **已修复** | `json_kit.from_json_str(T, s)` / `from_json_slice(T, sl)` 含 `BorrowedOrder<...>` 全通 |
| 3 | `where requires A :- Trait` 约束常规 `comptime A: Type` 参数时，函数体未注册该 trait bound | `fcu_elab` (`[E2237]`) | **已修复** | `json_kit/src/writer.fl` `grow_vec_with_alloc(A, ...)` 正常编译通过 |
| 4 | 同一函数混用常规 `comptime T: Type` 参数与 `where W` 子句参数导致参数数不匹配 | `fcu_iir` / LLVM verify | **已修复** | `json_kit/src/codec.fl` `encode_vec_numeric_fast(T, ...)` 与 `soa_kit` `dealloc_soa_block(T, ...)` 全通 |

---

## 1. 常规 `comptime U: Type` 接收中性 NF 类型表达式时，返回类型未做符号替换

### 现象
在泛型上下文（尚未单态化）中，将依赖外层泛型参数的延迟/中性 normal-form 类型表达式（例如 `meta.structs.FieldType(T, field)`、`meta.enums.VariantFieldType(Self, v, f)`）传给形如 `fn f(comptime U: Type, ...) -> *U`（或 `-> ?U`、`-> U`）的函数时：
- 若传入具体类型（`u8`、`SegmentHeader`）或裸外层泛型参数（`T`），返回类型 `*U` 可正常替换为 `*u8` / `*T`；
- 若传入中性 NF 类型表达式 `FieldType(T, field)`，`fcu_elab` 未能保留 `U := FieldType(T, field)` 的符号替换，导致返回类型中的 `U` 退化为未解推断变量 `_`（在 `meta/deriving/*` 中触发 `_ does not implement ComptimeClone` 等级联错误）。

### 最小复现
```flurry
-- 1) 运行时泛型 + FieldType(T, field)
unsafe fn read_col_slot(addr: usize, comptime field: Symbol) -> meta.structs.FieldType(T, field)
where
    T: Type,
    requires Type.predicates.is_struct(T),
{
    -- raw_ptr(comptime U: Type, addr: usize) -> *U
    let ptr = builtin.mem.raw_ptr(meta.structs.FieldType(T, field), addr);
    builtin.mem.read(ptr)
}

-- 2) 编译期元编程 + VariantFieldType(Self, v, f)
-- 将 meta.Object.value(self, comptime T: Type, index: Integer) -> ?T 改为常规 comptime 参数后，
-- meta/deriving/* 中传入 `const fty = enums.VariantFieldType(Self, v, f); obj.value(fty, i)`
-- 报错：`_ does not implement ComptimeClone`。
```

### 预期行为
常规 `comptime U: Type` 参数在泛型体检查阶段应与 `where U: Type` 子句参数一致：对尚未可求值的中性 NF 类型表达式执行符号替换（`U := FieldType(T, field)`），保留到外层泛型单态化后再求值。

---

## 2. 常规 `comptime T: Type` 接收运行时依赖类型时，`drop_ty` 残留未解 runtime hole

### 现象
当函数的返回类型引用常规 `comptime T: Type` 参数，且调用处传入含 runtime hole 的运行时依赖类型（例如携带 `quote allocator` 的结构体 `BorrowedOrder<.A = ArenaAllocator, .allocator = arena.ref>`）时，前端类型检查通过，但 IIR 验证与 LLVM 发射阶段失败：

```text
luna: error: CGU `pkg0_mod0_s0` direct LLVM-C emission failed:
  (emit-error verification-failed (iir-error unresolved-hole "inst[2].drop_ty" (index 0) (sort runtime)))
```

将同一个函数改回 `where T: Type` 子句参数（`from_json_str<BorrowedOrder<.A = ArenaAllocator, .allocator = arena.ref>>(s)`）即可正常通过。

### 最小复现
```flurry
use std.mem.ArenaAllocator;

pub fn from_json_str(comptime T: Type, input: str) -> !DeserializeErr T
where
    requires T :- JsonDecode,
{
    var reader = JsonRawReader.from_str(input);
    let value = T.decode_json_raw(reader.ref, 0usize, 64usize)!;
    reader.ref.expect_eof()!;
    value
}

-- 调用处（packages/json_kit/src/lib.fl:888）：
var arena = ArenaAllocator.new();
let clean = from_json_str(BorrowedOrder<.A = ArenaAllocator, .allocator = arena.ref>, clean_json)!;
```

### 预期行为
常规 `comptime T: Type` 参数在接收运行时依赖类型时，应与 `where T: Type` 一样在调用点正确绑定 runtime hole 到返回值类型及其 `drop_ty`（以及环境交付计划）。

---

## 3. `where requires A :- Trait` 约束常规 `comptime A: Type` 参数在函数体未生效

### 现象
在函数签名中将 `A` 声明为常规参数 `comptime A: Type`，并在 `where` 子句中写 `requires A :- Allocator` 时，函数体内通过 `alloc.as(Allocator)` 调用 trait 方法报 `[E2237]`：

```text
[E2237] Error: trait bound not satisfied: `<type parameter>` does not implement `Allocator`
     ╭─[ /home/fin/luna/packages/json_kit/src/writer.fl:529:9 ]
     │
 529 │         alloc.as(Allocator).allocate(new_layout) match {
     │         ────────────────────┬───────────────────
     │                             ╰───────────────────── `<type parameter>` does not implement `Allocator`
─────╯
```

### 最小复现
```flurry
use std.mem.{Allocator, Layout};

fn alloc_with(comptime A: Type, raw_alloc: usize, layout: Layout)
where
    requires A :- Allocator,
{
    let alloc = unsafe { builtin.mem.raw_ptr(A, raw_alloc) };
    let _ = alloc.as(Allocator).allocate(layout);
}
```

### 预期行为
`where requires A :- Trait` 无论 `A` 声明在 `where` 子句还是常规 `comptime A: Type` 参数中，都应在函数体的 trait bound 上下文中注册 `A :- Trait`。

---

## 4. 混用常规 `comptime T: Type` 与 `where W` 子句参数导致单态化/codegen 参数数不匹配

### 现象
同一函数同时包含常规 `comptime T: Type` 参数与 `where W` 子句类型参数时：
1. `builtin.mem.ptr_cast(ptr: *From, comptime To: Type) -> *To where From` 在 `fcu_iir` 报 `failed to specialize builtin.ptr_cast with 1 type arg(s)`；
2. `encode_vec_numeric_fast(comptime T: Type, base: usize, len: usize, out: *W) -> ... where W :- ByteWriter` 在 LLVM 预优化验证阶段报参数个数不匹配：

```text
luna: error: CGU `pkg9_mod1_s2` direct LLVM-C emission failed:
  (emit-error sink "LLVM module verification failed (pre-opt): Incorrect number of arguments passed to called function!
    %call9 = call fastcc { i8, [3 x i64] } @_FL_json_kit__encode_vec_numeric_fast_b5bf733f22bf5ae7(i64 %load_36, ptr %load_17, ptr %load_28)
  ")
```

### 最小复现
```flurry
fn encode_fast(comptime T: Type, base: usize, len: usize, out: *W) -> bool
where
    W :- builtin.fmt.ByteWriter,
{
    let _ = Type.size_of(T);
    let _ = out;
    len > 0usize
}
```

### 预期行为
常规 `comptime` 参数与 `where` 子句类型参数应能自由正交组合，在单态化与 LLVM ABI 降码中保持调用方与被调方参数列表一致（所有编译期擦除参数一致剥离）。

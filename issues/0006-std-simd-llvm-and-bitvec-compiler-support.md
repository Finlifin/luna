# Issue 0006: `std.simd` 直通 LLVM 向量后端与 `BitVec` / `BitVecUtil` 编译器支持清单

- **日期**：2026-12-10
- **基线提交**：`0f3a2c8a`（`dev`）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Flurry 侧标准库已完成并验证（`library/builtin/numeric/bitvec.fl`、`library/builtin/protocols/deriving/bitvec_util.fl`、`library/std/simd_impl/*`、`packages/simd` 兼容层、`packages/bitset` 与 `packages/math_linalg` 范式升级）；按作者要求暂不改动 `compiler/`，由负责编译器的代理据此推进编译器侧实现。
- **相关库代码**：
  - `library/builtin/numeric/bitvec.fl`（`UnsignedInteger`、`SignedInteger`、`BitIndexIter`、`RevBitIndexIter`、`BitVecUtil`、`BitVec<1..128>`）
  - `library/builtin/protocols/deriving/bitvec_util.fl`（`derive fn by_bitvec for BitVecUtil` + 24 个内置类型派生）
  - `library/std/simd_impl/{backend.fl, mask.fl, vec.fl, x86.fl, swar.fl, bytes.fl}`（`std.simd`）

---

## 一、`std.simd` 直通 LLVM 向量后端（架构升级需求）

当前 `std.simd` 已在 `library/std/simd_impl/` 中提供完整的高层类型与接口（`Simd<T, N>`、`Mask<N>`、`NativeSimd<T>`、`NativeMask<T>`、运算符重载、`Index`/`IndexMut`、`SpaceApply` 掩码与 `pshufb` LUT swizzle、predicated load/store、`compress`/`expand`/归约等），并在 `backend.fl` 与 `vec.fl` 的 `hw_*` 分派层预留了后端接缝。

目前瓶颈在编译器后端：
1. `compiler/luna/src/host/llvm.rs` 的 `enum Ty` 尚无一等向量类型 `Ty::Vector`（`<N x T>` / `<N x i1>`）；`Simd<T, N>` 只能以 `Array<T, N>`（`[N x T]`）存储。
2. `compiler/luna/src/host/llvm/x86.rs` 仅面向 x86-64 ISA intrinsic，每次调用都需通过 `alloca` + `store` + `load`（`array_to_vec` / `vec_to_array`）在 `[N x T]` 与 `<N x T>` 之间倒腾，且缺少标量宽度以外元素类型（如 `f32`/`i16`/`u16`/`u64` 算术与比较）与非 x86-64（AArch64 NEON / Wasm SIMD128 / RISC-V）的直接向量降码。

### A1. 一等 LLVM 向量类型表示（`Ty::Vector` / `SimdStorage<T, N>`）

#### 设计目标
使 `Simd<T, N>` 底层存储直接降码为 LLVM 向量 `<N x T>` 并保持自然向量对齐，消除栈来回溢出与 `alloca` 拷贝，使向量运算全程驻留在 SSA 向量寄存器（`xmm`/`ymm`/`zmm`/`v0..v31`/`v128`）中。

#### 推荐接线方式（沿用现有 `language-items.conf` normal-form 角色机制）
1. **`library/std/simd_impl/backend.fl` + `library/language-items.conf`**：
   - 绑定 `simd-vector-type = std.simd_impl.backend.SimdStorage`（或引入布局属性 `^attrs.simd_vector`，与 `array-type` / `maybe-uninit-storage-type` 机制同构）。
   - 元素约束：`T` 为标量机器类型（`u8..u64`, `i8..i64`, `usize`, `isize`, `f16`, `bf16`, `f32`, `f64`），`N` 为 `1..=64` 的 2 次幂（或任意正整数，由 LLVM 后端自动合法化拆分）。
2. **`compiler/luna/src/host/llvm.rs` (`enum Ty`)**：
   - 新增 `Ty::Vector { elem: Box<Ty>, len: usize }`：
     - LLVM 类型串：`format!("<{} x {}>", len, elem.llvm())`（例如 `<32 x i8>`、`<4 x double>`、`<16 x i32>`）。
     - 布局尺寸：`elem.size() * len`。
     - 自然对齐：`min(next_power_of_two(elem.size() * len), target_max_vector_align)`（16 / 32 / 64 字节对齐，确保 `vmovdqa`/`vmovapd` 对齐加载可用）。
   - `Simd<T, N>` 单字段透明包装 `SimdStorage<T, N>` 时，直接以 `<N x T>` SSA 值传递，避免逐元素 `insertvalue`/`extractvalue`。
   - 当用户通过 `Index`/`IndexMut` 取某 lane 地址（`&v[i]` / `v[i].* = x`）时，仅在必要处物化到对齐栈槽；常规按值读取/写入优先降为 `extractelement` / `insertelement`。

---

### A2. 目标无关可移植 `host-intrinsic.simd_*` 集合

在 `compiler/nir/src/intrinsics.rs`、`library/language-items.conf`、`compiler/luna/src/host/llvm/simd.rs`（新建，与 `x86.rs` 并列）以及 `compiler/fcu_iir/`（如适用）中接入目标无关的 LLVM 向量 intrinsic，让 LLVM 依据 `--target-cpu` / `-C target-feature` 自动为 x86-64（SSE2/SSSE3/AVX2/AVX-512）、AArch64（NEON）、Wasm（SIMD128）生成最优机器码：

| 类别 | `host-intrinsic` 名称 | 签名形态 | LLVM IR 降码目标 |
|---|---|---|---|
| **内存 I/O** | `simd_load_unaligned` | `(addr: usize) -> Vec<T, N>` | `load <N x T>, ptr %p, align 1` |
| | `simd_load_aligned` | `(addr: usize) -> Vec<T, N>` | `load <N x T>, ptr %p, align <vec_align>` |
| | `simd_store_unaligned` | `(addr: usize, v: Vec<T, N>) -> void` | `store <N x T> %v, ptr %p, align 1` |
| | `simd_store_aligned` | `(addr: usize, v: Vec<T, N>) -> void` | `store <N x T> %v, ptr %p, align <vec_align>` |
| | `simd_masked_load` | `(addr: usize, mask: u64, passthru: Vec<T, N>) -> Vec<T, N>` | `trunc i64 -> iN` + `bitcast iN to <N x i1>` + `call @llvm.masked.load.vNT.p0` |
| | `simd_masked_store` | `(addr: usize, mask: u64, v: Vec<T, N>) -> void` | `bitcast iN to <N x i1>` + `call @llvm.masked.store.vNT.p0` |
| **构造 / Lane** | `simd_splat` | `(val: T) -> Vec<T, N>` | `insertelement <N x T> poison, T %val, i32 0` + `shufflevector ..., zeroinitializer` |
| | `simd_extract` | `(v: Vec<T, N>, lane: usize) -> T` | `extractelement <N x T> %v, i64 %lane` |
| | `simd_insert` | `(v: Vec<T, N>, lane: usize, val: T) -> Vec<T, N>` | `insertelement <N x T> %v, T %val, i64 %lane` |
| | `simd_cast` | `(v: Vec<T, N>) -> Vec<U, N>` | `sext`/`zext`/`trunc`/`sitofp`/`uitofp`/`fptosi`/`fptoui`/`fpext`/`fptrunc` |
| | `simd_bitcast` | `(v: Vec<T, N>) -> Vec<U, M>` | `bitcast <N x T> %v to <M x U>`（要求等字节宽） |
| **算术 / 数学** | `simd_add` / `simd_sub` / `simd_mul` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `add`/`sub`/`mul`（整数）或 `fadd`/`fsub`/`fmul`（浮点） |
| | `simd_div` / `simd_rem` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `udiv`/`sdiv`/`fdiv`、`urem`/`srem`/`frem` |
| | `simd_neg` | `(v: Vec<T, N>) -> Vec<T, N>` | `sub <N x iW> zeroinitializer, %v` / `fneg <N x fp> %v` |
| | `simd_abs` | `(v: Vec<T, N>) -> Vec<T, N>` | `@llvm.abs.vNiW(%v, i1 false)` / `@llvm.fabs.vNfp(%v)` |
| | `simd_min` / `simd_max` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `@llvm.umin`/`smin`/`minnum`、`@llvm.umax`/`smax`/`maxnum` |
| | `simd_sat_add` / `simd_sat_sub` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `@llvm.uadd.sat` / `@llvm.sadd.sat` / `@llvm.usub.sat` / `@llvm.ssub.sat` |
| | `simd_fma` | `(a, b, c: Vec<T, N>) -> Vec<T, N>` | `@llvm.fma.vNfp(%a, %b, %c)` |
| | `simd_sqrt` / `floor` / `ceil` / `trunc` / `round` | `(v: Vec<T, N>) -> Vec<T, N>` | `@llvm.sqrt` / `floor` / `ceil` / `trunc` / `roundeven` |
| **位运算 / 移位** | `simd_and` / `or` / `xor` / `not` / `andnot` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `and` / `or` / `xor`（浮点经 `bitcast` 到等宽整数向量） |
| | `simd_shl` / `simd_shr` | `(v: Vec<T, N>, shift: Vec<T, N>) -> Vec<T, N>` | `shl` / `lshr`（无符号） / `ashr`（有符号） |
| | `simd_rotl` / `simd_rotr` | `(v, shift: Vec<T, N>) -> Vec<T, N>` | `@llvm.fshl.vNiW(%v, %v, %shift)` / `@llvm.fshr.vNiW` |
| | `simd_ctpop` / `ctlz` / `cttz` / `bswap` | `(v: Vec<T, N>) -> Vec<T, N>` | `@llvm.ctpop` / `ctlz` / `cttz` / `bswap` |
| **比较 / 掩码** | `simd_eq` / `ne` / `lt` / `le` / `gt` / `ge` | `(a, b: Vec<T, N>) -> u64` | `icmp`/`fcmp` -> `<N x i1>` -> `bitcast <N x i1> to iN` -> `zext iN to i64` |
| | `simd_select` | `(mask: u64, on_true, on_false: Vec<T, N>) -> Vec<T, N>` | `trunc i64 to iN` -> `bitcast iN to <N x i1>` -> `select <N x i1>` |
| | `simd_msb_mask` | `(v: Vec<u8, N>) -> u64` | `icmp slt <N x i8> %v, zeroinitializer` -> `bitcast <N x i1> to iN` -> `zext to i64` |
| **归约** | `simd_reduce_add` / `mul` / `min` / `max` / `and` / `or` / `xor` | `(v: Vec<T, N>) -> T` | `@llvm.vector.reduce.{add,fadd,mul,fmul,umin,smin,fmin,umax,smax,fmax,and,or,xor}` |
| **置换 / 查表** | `simd_swizzle_dyn` | `(tbl: Vec<u8, N>, idx: Vec<u8, N>) -> Vec<u8, N>` | x86 下 `@llvm.x86.{ssse3.pshuf.b.128, avx2.pshuf.b, avx512.pshuf.b.512}`；NEON 下 `tbl`；其他回退 |
| | `simd_reverse` | `(v: Vec<T, N>) -> Vec<T, N>` | `shufflevector <N x T> %v, poison, <N x i32> <N-1, ..., 0>` |
| | `simd_interleave_lo` / `hi` | `(a, b: Vec<T, N>) -> Vec<T, N>` | `shufflevector <N x T> %a, <N x T> %b, <...>` |
| | `simd_compress` / `simd_expand` | `(v: Vec<T, N>, mask: u64, fill: T) -> ...` | AVX-512 `vpcompress`/`vpexpand` 或可移植回退 |

#### A3. 纯度证据（P4 Purity）
请将不触碰内存的纯值 SIMD/位操作 intrinsic（全部算术、位运算、比较、选择、归约、置换，以及现有 `X86.bmi1.{tzcnt64, blsr64, blsi64}` 与 `X86.pclmul.clmul_prefix_xor`）纳入 P4 纯函数证据白名单，使 `Mask<N>.{first_set, clear_lowest, lowest_only, prefix_xor}` 与 `Simd<T, N>` 纯值方法可标为 `pure fn`。

> **切换平滑性**：`A1`–`A3` 落地后，`library/std/simd_impl/{backend.fl, vec.fl, mask.fl}` 只需在内部将 `hw_*` 切换到 `LlvmSimd.*'intrinsic`，无需修改任何 `std.simd` 公开 API。

---

## 二、编写 `BitVec`、`BitVecUtil` 与 `std.simd` 暴露的语言/编译器缺口

以下问题均在编写与编译 `library/builtin/numeric/bitvec.fl`、`library/builtin/protocols/deriving/bitvec_util.fl`、`library/std/simd_impl/*` 及下游包测试时实际触发。每一项均给出最小复现、实际诊断、预期行为及当前库中的临时绕过点。

---

### B1. `BitVec<N>` 在 `impl` 与类型构造边界不支持符号宽度 `N`

#### 现象
对泛型宽度 `BitVec<N>` 编写统一 `impl` 或在返回类型中构造符号宽度的 `BitVec<N>` 直接失败：
```text
Error: BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary
```

#### 最小复现
```flurry
impl BitVec<N> where N: Integer {
    pub pure fn width() -> Integer { N }
}
```
同样影响 `Mask<N>` 上的通用桥接方法：
```flurry
impl Mask<N> where N: usize {
    pub pure fn to_bitvec(self) -> BitVec<mask_bit_width(N)> { ... }
}
```

#### 预期行为
允许符号宽度 `BitVec<N>` 出现在泛型声明、`impl BitVec<N>` 与方法签名中，并在单态化时将 `N` 具体化为机器布局宽度。

#### 解锁的库升级
将 `library/builtin/numeric/bitvec.fl` 中 8 份按具体宽度重复编写的 `impl BitVec<1/2/4/8/16/32/64/128>` 以及 `library/std/simd_impl/mask.fl` 中 6 份 `impl Mask<2/4/8/16/32/64>` 合并为单一通用实现，并支持任意位宽（如 `BitVec<3>`、`BitVec<12>`、`BitVec<24>`、`BitVec<48>`）。

---

### B2. Trait 与 `pure fn` 中依赖 `comptime` 值参数的依赖返回类型（`x.bits(0..32) -> u32`）

#### 现象
作者期望的终态签名是：
```flurry
pub trait BitVecUtil {
    pure fn bits(*self, comptime range: Range<Integer>) -> UnsignedInteger(range);
}
-- 调用：let lo: u32 = word.bits(0..32);
```
当前编译器在四条路径上依次阻断该写法：

1. **直接依赖普通 `comptime` 值参数的返回类型（无 `defer`）**：
   ```flurry
   pub fn extract_w(x: u64, comptime w: Integer) -> UnsignedIntForWidth(w) { ... }
   ```
   报错：`Error: type computation depends on an unavailable function input; invocation-time type elaboration is not yet implemented`（同样阻断 `Mask<N>.to_bitmask(self) -> UnsignedIntForWidth(mask_bit_width(N))`）。
2. **Trait 签名中使用 `-> defer ...`**：
   ```flurry
   pub trait BitVecUtil {
       fn bits(*self, comptime range: Range<Integer>) -> defer UnsignedInteger(range);
   }
   ```
   报错：`Error: deferred interface and effect signatures are not yet implemented`。
3. **Trait 方法使用高阶关联类型族 `BitsResult<range>` 配合行内 `comptime range: Range<Integer>` 参数**：
   ```flurry
   pub trait BitVecUtil {
       assoc BitsResult: for<r: Range<Integer>> Type = |r: Range<Integer>| -> Type { UnsignedInteger(r) };
       fn bits(*self, comptime range: Range<Integer>) -> BitsResult<range>;
   }
   ```
   类型检查通过，但进入原生准备阶段失败：
   ```text
   Error: cannot prepare resource-checked native compilation: associated Type normalization of ... (call-arguments ((bound (depth 0) (index 1) (sort comptime-value)))): invalid binder reference 0:1
   ```
   （当前绕过：把 `range: Range<Integer>` 移入 `where` 子句 `fn bits(*self) -> BitsResult<range> where range: Range<Integer>`，调用写成 `word.bits<0..32>()`，可完整编译与原生运行。）
4. **`pure fn` 搭配延迟或关联类型族返回域**：
   - `pub pure fn extract_bits_u64(x: u64, comptime range: Range<Integer>) -> defer UnsignedInteger(range)` 报错：`pure open definitions with pending domains require definition-side behavior evidence not yet represented`。
   - `derive fn by_bitvec` 内 `pure fn bits(*self) -> BitsResult<range> where range: Range<Integer>` 报错：`pure open definition behavior check requires known result domain`。

#### 预期行为
1. 支持 trait 方法中的依赖返回类型（包括 `-> UnsignedInteger(range)` / `-> defer UnsignedInteger(range)` 以及行内 `comptime range: Range<Integer>` 传参给 `BitsResult<range>` 时正确计算 De Bruijn binder index）。
2. 支持对带待定/关联返回域的 `pure` 开放定义进行定义侧与实例化侧纯度检查。

#### 解锁的库升级
`BitVecUtil` 即可直接支持 `word.bits(0..32)` / `word.sbits(4..8)` / `word.with_bits(16..32, 0x1234u16)`（同时兼容 `where` 形式）并全量标为 `pure fn`；`Mask<N>.to_bitmask()` 可统一收归单一 `impl Mask<N>`。

---

### B3. 泛型/分阶段函数体内 `BitVec` 切片不接受 comptime `Range` 端点表达式

#### 现象
即使 `range: Range<Integer>` 是编译期参数，在开放泛型或派生方法体内对其端点切片：
```flurry
let raw: u128 = self.*'bitvec.as(u128);
const START: Integer = range.start;
const END: Integer = range.end;
raw'bitvec[START..END].as(UnsignedInteger(range))
```
报错：
```text
Error: BitVec slice width is not comptime-known; provide a BitVec<N> result context and establish the endpoint difference
```

#### 预期行为
当 `START`、`END` 为编译期整数表达式且在实例化时已知差值 `END - START` 时，应允许 `bv[START..END]` 延迟到实例化阶段求得具体 `BitVec<END - START>`（或利用 `UnsignedInteger(range)` 的结果上下文完成位宽求值）。

#### 解锁的库升级
`library/builtin/protocols/deriving/bitvec_util.fl` 中 `bits`/`sbits`/`low_bits`/`high_bits` 可移除按 `<= 8 / <= 16 / <= 32 / <= 64 / <= 128` 展开的移位+定宽切片代码，直接写作一行 `raw'bitvec[range.start..range.end].as(...)`。

---

### B4. 开放泛型函数体中 `inline when` / `inline if` / `const` 过早求值

在 `library/std/simd_impl/{vec.fl, mask.fl}` 与 `bitvec_util.fl` 中反复触发以下五类开放体求值缺陷：

1. **复合条件 `T == X and N == K and comptime_fn()`**：
   ```flurry
   impl Simd<T, N> where T: Type, N: usize {
       pub fn add(self, other: Self) -> Self {
           inline when {
               T == f64 and N == 8 and x86.has_avx512f() => ...,
               else => ...,
           }
       }
   }
   ```
   报错：`Error: required comptime evaluation failed: type contract could not be resolved during comptime evaluation`。
2. **`inline when` / `inline if` 直接判断抽象值参数 `N: usize`**：
   ```flurry
   impl Mask<N> where N: usize {
       pub pure fn from_bits(bits: u64) -> Self {
           inline if N >= 64 { ... } else { ... }
       }
   }
   ```
   报错：`Error: required comptime evaluation failed: abstract value could not be resolved during comptime evaluation`（`inline when { N == 64 => ... }` 同样报错；当前被迫降级为运行时 `if`/`when` 依赖 LLVM 常量折叠）。
3. **`inline when` / `const` 中对抽象类型求 `Type.size_of(T)` 或 `Type.size_of(Array<T, N>)`**：
   ```flurry
   const total_bytes: usize = Type.size_of(Array<T, N>);
   inline when { total_bytes == 64 => ..., else => ... }
   ```
   报错：`type mismatch during comptime evaluation` / `type contract could not be resolved during comptime evaluation`。
4. **嵌套在延迟 `inline when { T == f64 => ... }` 内的 `inline if x86.has_sse2()` 未在 P4 前规约**：
   ```flurry
   inline when {
       T == f64 => when {
           N == 2 => inline if x86.has_sse2() { ... } else { ... },
           else => ...,
       },
       else => ...,
   }
   ```
   报错：`[E7010] Error: static flow verification failed: comptime-only value cannot inhabit runtime storage; Splice is required`（当前绕过：必须将所有 `inline if x86.has_*()` 抽离到不含外层 `inline when` 的独立 `hw_*` 顶层辅助函数中）。
5. **开放体转发抽象 `where range: Range<Integer>` 时过早对函数体内 `const _OK = validate_bit_bounds(...)` 求值**：
   在 `set_bits_range` 内转发 `self.with_bits<range>(value)` 会触发 `validate_bit_bounds` 对抽象 `range` 过早求值并报 `type mismatch during comptime evaluation`。

#### 预期行为
在开放泛型函数体检查阶段：
- 任何依赖抽象类型参数（`T`）或抽象编译期值参数（`N`、`range`）的 `inline if` / `inline when` / 局部 `const` 都应统一保留为残余（residual），待单态化具体化后再求值并剪枝死分支；
- 与抽象参数无关的内层 `inline if x86.has_*()`（仅依赖 `build.target`）应在进入 P4 前完成规约，或由 P4 识别 `inline if` 条件处于 comptime 阶段而无需 `Splice`。

---

### B5. `inline when` 对关联类型族的死分支检查引发 PTC 矛盾（`no-applicable-candidate`）

#### 现象
在 `derive fn by_bitvec` 中，当 `BitsResult<range>` 已经匹配前一条 `inline when` 分支（例如 `BitsResult<range> == u16` 为真）时，编译器仍会在否定前提 `not (u16 == u16)` 下检查后续分支，导致 PTC 上下文矛盾并使后续分支中的 trait / 关联类型选择失败（`no-applicable-candidate`）。

#### 最小复现
```flurry
fn narrow(value: BitsResult<range>) -> u128 where range: Range<Integer> {
    inline when {
        BitsResult<range> == u8 => value.as(u128),
        BitsResult<range> == u16 => value.as(u128),
        BitsResult<range> == u32 => value.as(u128),
        else => 0u128,
    }
}
```
（当前绕过：把收窄逻辑抽到普通泛型函数 `unsigned_value_to_u128<V>(value: V)` 上对裸类型参数 `V` 做 `inline when`。）

#### 预期行为
当 `inline when` 的某一分支条件在编译期已求值为 `true` 时，应短路跳过后续不可达分支的检查，或在矛盾前提下将不可达分支标记为死代码而非报告 `no-applicable-candidate`。

---

### B6. P4 整数除法安全检查 `[E7002]` 未能证明 `usize` 常量与 `elem > 0usize` 非零

#### 现象
在运行时与 `pure comptime fn` 中，即使除数是显式非零 `usize` 字面量（`2usize`、`16usize`）或已经由 `if elem > 0usize` 守护，静态检查仍报 `[E7002]`：

#### 最小复现
```flurry
pub pure comptime fn half_bytes(bytes: usize) -> usize {
    bytes / 2usize
}

pub fn align16_floor(i: usize) -> usize {
    (i / 16usize) * 16usize
}

pub pure comptime fn div_if_pos(bytes: usize, elem: usize) -> usize {
    if elem > 0usize { bytes / elem } else { 1usize }
}
```
三例均报：
```text
[E7002] Error: integer division or remainder could not be proven safe
  divisor is not proven to be nonzero
```
此外 `u8/u16/u32/u64` 的 `if b == 0u8 { 0u8 } else { a / b }` 亦无法通过非零证明（必须改用 `.wrapping_div(b)`）。

#### 预期行为
1. 非零整数常量（含 `usize`、`u8..u128`）自动满足非零前置条件。
2. `if b != 0`、`if b == 0 { ... } else { ... }`、`if b > 0` 应沿控制流向无符号/有符号除数传播非零区间事实。

---

### B7. 泛型函数内 `for x in iter`（inline-effect 迭代）拒绝捕获泛型聚合体（`[E7104]`）

#### 现象
在泛型 `impl Simd<T, N>` 中使用 `for i in mask.set_bits()` 写入局部 `Array<T, N>`：
```flurry
pub fn select(self, mask: Mask<N>, other: Self) -> Self where requires T :- Copy {
    var out = other.data;
    for i in mask.set_bits() {
        if i < N {
            out[i].* = self.data[i].*;
        }
    }
    Simd<T, N> { data: out }
}
```
报错：
```text
[E7104] Error: borrowed pointer or reference violation
  handler aggregate capture requires scalar data without pointer or callable fields
```
（当前绕过：在 `vec.fl` 的 `load_masked`/`store_masked`/`select`/`compress`/`expand` 五处退回手写 `var it = mask.set_bits(); while true { it.next() match { ... } }`。）

#### 预期行为
当 `T :- Copy` 且 `out` / `self` 仅在单次非逃逸 inline-effect 循环体中被借用读写时，`for` 处理器应允许捕获普通聚合体（如 `Array<T, N>`、`Simd<T, N>`），避免库作者在泛型容器与 SIMD 代码中退回手动 `StepIterator.next()` 循环。

---

### B8. 临时值字段投影 `[E7105]` 与右值调用 `*self` 方法的自动物化

#### 现象
1. **临时结构体字段投影**：
   ```flurry
   var out = Self.splat(fill).data;
   ```
   报错：`[E7105] Error: resource cleanup or ownership tracking error: temporary projection has no owned field layout`（必须拆成两行 `let filled = Self.splat(fill); var out = filled.data;`）。
2. **右值表达式直接调用 `*self` 接收者方法**（极度影响 `BitVecUtil`、`Eq`、`Clone` 链式体验）：
   ```flurry
   store_word(dst, i, load_word(dst, i).bit_or(load_word(src, i)));
   ```
   报错：`Error: address-of requires a local or field place`（必须先绑定 `let a = load_word(dst, i); a.bit_or(...)`）。

#### 预期行为
1. 临时值拥有其完整布局，支持直接字段投影并正确参与所有权与清理跟踪。
2. 对接受 `*self` 的方法调用，若接收者是临时右值表达式，按 Flurry 自动借用语义自动物化到语句级临时栈槽并取地址，使 `load_word(dst, i).bit_or(w)`、`get_header().bits<0..4>()` 等链式写法自然成立。

---

### B9. `derive fn` 生成方法与只读 `*self` 方法的 P4 `pure fn` 证据

#### 现象
1. 在 `trait BitVecUtil` + `derive fn by_bitvec` 中，即使方法只读 `*self` 且仅调用纯数学 intrinsic：
   ```flurry
   pure fn bit(*self, index: usize) -> bool { ... }
   ```
   以及完全不含 `*self` 的静态构造器：
   ```flurry
   pure fn low_mask(count: usize) -> Self { ... }
   ```
   均在 P4 阶段报错：`Error: runtime pure function '<name>' lacks P4 evidence for its calls, storage or resource behavior`。
2. 这导致用户无法在 `pure fn`（例如 `packages/bitset/src/word_ops.fl` 的 `pub pure fn bit_not_u64` / `low_mask_u64`）中直接调用 `w.bit_not()` 或 `u64.low_mask(...)`，只能回退到 `BitVec<64>` 具体固有方法。

#### 预期行为
1. 仅读取 `*self` 而不写入任何指针/全局状态的 trait / derived 方法应通过 P4 纯度检查。
2. `derive fn` 生成的纯方法在具体目标类型上展开后，应按展开体（不含已剪枝的死分支）建立 P4 纯度证据。

---

### B10. 多目标类型 `derive` 语法支持（`derive Trait for T1, T2, ...;`）

#### 现象
当前支持单目标多 trait（`derive Copy, Clone, Eq, BitVecUtil for PacketHeader;`），但为多个内置原始类型派生同一 trait 时：
```flurry
derive BitVecUtil for u8, u16, u32, u64;
```
触发语法错误：`[E2004] expected ;, found ,`，导致 `library/builtin/protocols/deriving/bitvec_util.fl` 末尾必须展开为 24 条独立的 `derive BitVecUtil for ...;` 语句。

#### 预期行为
可按需在语法上支持 `derive <Traits> for <Type1>, <Type2>, ...;`（或明确在正式语法文档中固定为单目标形式）。

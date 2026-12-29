# builtin.math 的原生验收

`math` 由 `builtin.prelude` 默认导入，使用者直接写 `math.sqrt<f32>(81.0)`。
它仍是 builtin 的模块；不需要创建独立 math 包，也不需要手工指定 intrinsic
或 Copy/Drop 绑定。声明和 LLVM 操作的对应关系由 sysroot 提供。

真实消费者示例见
[host-math-tests.fl](../../development/examples/host-math-tests.fl)。
示例只使用公开类型，没有直接访问编译器内置符号。十一项原生测试覆盖：

- f32/f64 的算术、舍入、负零、NaN 与最小次正规数。
- 位计数的零输入、位反转、字节交换及有符号位组合。
- 旋转量超过位宽或等于位宽，以及 funnel 两个输入不同的情况。
- 有符号和无符号饱和边界，最小负数的 wrapping_abs。
- 多个参数的源序求值，以及旋转包装复用输入时不重复求值。

在仓库根目录执行：

```sh
python3 -B development/library_check.py --release --timeout 900 --stage native-math
```

单独验证优化后的原生产物：

```sh
python3 -B development/check.py --timeout 900 -- run --release -p luna -- development/examples/host-math-tests.fl --sysroot library --test-native --fuel 2000000 --opt-level 3
```

将最后的 `3` 改为 `0` 可验证 O0。入口显式提供 200 万步预算：完整 sysroot
下 wrapping_abs 的契约检查会耗尽默认 10 万步预算。这里没有关闭契约或资源
检查，也没有改变整数溢出规则。该验收只覆盖 host pipeline 的 math 接口，
不代表全部内置包完成，也不承诺这些 LLVM 操作已能在 comptime VM 执行。

最终 residual 契约验证已省去供分析报告使用的逐检查点事实、聚合值和字段
路径快照；证明及成功路径上的事实更新仍然执行。优化器使用的分析入口继续
保留完整报告。该优化降低了验证开销，但尚不足以让上述全部用例在 10 万步
内完成，因此验收入口仍保留显式预算。

后续验证又省去了同一事实状态上的立即证明重放，并为无写入的标量短路
表达式保留入口状态，避免分支结束时重建相同存储的关系。右侧算术仍在
对应分支内检查溢出；含调用、指针读取或赋值的表达式不使用这条路径。
独立 i8 wrapping_abs 实例的 residual 验证从 135,634 步降到 128,643 步
（约 5.2%）。这是确定性工作预算的测量，不是端到端耗时，也不代表默认
10 万步已足够。回归同时检查错误保护条件的拒绝和右侧赋值的执行顺序。

`isnan`、`isinf`、`isfinite`、`isnormal`、`issubnormal` 和 `signbit`
也接受 `f16`、`bf16`。分类按原始格式进行，不先扩宽到 f32；因此次正规数
分类不会改变，符号位检查能识别负零与带符号 NaN。对应的 `meta.math`
函数遵循相同规则。半精度分类的 sysroot 集成测试覆盖 comptime 与 LLVM O0/O3；
这不代表其余半精度数学包装已实现。

半精度还支持 `abs`、`copysign` 和四种极值操作。前两者只修改符号位，
保留 NaN 载荷与 signaling 位。`minimum/maximum` 传播 NaN；
`minimumnum/maximumnum` 在仅一侧为 NaN 时选择数值。最小值选择负零，
最大值选择正零。`meta.math` 提供相同的 comptime 行为。

半精度的 `floor`、`ceil`、`trunc`、`roundeven`、`round` 返回相同浮点类型。
`roundeven` 的中点取偶数，`round` 的中点远离零；所有操作保留零的符号，
无穷不变，NaN 仍为 NaN。bf16 在 LLVM 路径中精确扩宽到 f32 后取整，
结果可精确表示为 bf16，因此回存不引入第二次舍入。

`sqrt` 接受 f16/bf16，按最近偶数舍入返回原类型。负零仍为负零，正无穷
保持不变；负非零输入与 NaN 输入产生 NaN，不承诺 NaN 的具体载荷。
f16 使用 LLVM half sqrt，bf16 使用精确扩宽后的 f32 sqrt，再按最近偶数
舍入回 bf16。对 bf16 输入，这条路径不会因中间舍入跨过 bf16 的舍入中点。

`ldexp` 同样接受 f16/bf16，指数参数保持 i32。缩放不先生成浮点数
`2^exponent`：极端正指数使非零有限值溢出为同号无穷，极端负指数使其
下溢为同号零；零与无穷在任意指数下保持不变，NaN 仍为 NaN。次正规
结果按最近偶数舍入，允许舍入后进位到最小正规数。VM 的指数调整采用
有界整数运算，覆盖 i32 的全部取值而不按指数大小分配内存或循环。

`fma` 支持 f16/bf16，计算精确乘积与加数之和后只做一次目标格式舍入。
不能用普通乘法加法替代，也不能简单扩宽到 f32 做 fma 后再缩窄：后者
仍可能出现双舍入。当前 LLVM 21 x86_64 后端存在这种
[可复现的 half fma 行为](../../development/repros/half-fma-double-rounding.ll)。
Flurry 的半精度 lowering 在 f64 中精确表示乘积，再用 TwoSum 保存加法
残差；缩窄前采用 round-to-odd 保留结果位于目标舍入中点哪一侧的信息。
bf16 直接从该 f64 中间值缩窄，不再经过 f32。特殊值和有符号零遵循
融合乘加规则；不把 NaN 载荷作为接口承诺。

## 运行时算法

通过默认导入的 `math.algo` 访问 `builtin.math.algo`。这些算法用 Flurry
实现，可组合使用上面的标量函数。序列操作接收切片，原地操作会修改底层元素。
需要额外存储时，调用方提供工作区或传入接收结果的回调。
[编译期算法](../meta/math.md#algorithms) 则使用列表和精确整数下标。

### 有序切片查找

传入 `Slice<T>` 和 `*T` 查找键，按 `Ord` 升序查找。函数只借用元素，无需 `T :- Copy`。

```flurry
let data = [1i32, 3i32, 3i32, 7i32];
let values = data.as_slice();
let key = 3i32;
let hit = math.algo.binary_search(values, key.ref);
let start = math.algo.lower_bound(values, key.ref);  -- 1
let end = math.algo.upper_bound(values, key.ref);    -- 3
```

- `binary_search` 返回 `math.algo.BinarySearch`，与 `builtin.mem.BinarySearch`
  是同一类型。命中返回 `.found(i)`，重复值可命中任意一个。未命中返回
  `.not_found(i)`，其中 `i` 是保持有序的插入位置。
- `lower_bound` 返回第一个不小于键的位置，`upper_bound` 返回第一个大于键的
  位置。匹配区间为 `[start, end)`，键不存在时两者相等。
- `binary_search_by(values, compare)` 用 `compare(*T) -> Order` 自定义顺序。
  按切片下标从小到大，比较结果应依次为 `.less`、`.equal`、`.greater`，
  每段可为空。例如降序切片可用 `|v: *i32| key.cmp(v)`。
- `partition_point(values, pred)` 接受先真后假的谓词，返回真前缀的长度。

下标为 `usize`，插入位置和分界点可等于切片长度。以上操作均使用二分查找，
比较次数为 O(log n)，不扫描验证有序性。空切片不调用回调。
编译期列表接口见 [meta.math.algo](../meta/math.md#ordered-list-search)。

### 通用序列算法

- `equal_range(values, key.ref)` 返回匹配下标的半开区间。
  `first_true(start, end, pred)` 在先假后真的区间中查找首个真值，
  `last_true` 在先真后假的区间中查找最后一个真值。两者都搜索
  `[start, end)`，无须构造切片，空区间或无匹配时返回 null。
- `is_sorted` 允许相等的相邻项。`argmin`、`argmax` 取首次出现的下标，
  `minmax` 一次遍历返回借用的最小和最大元素。后三者在空输入上返回 null。
- `partition(values, pred)` 将满足谓词的元素移到前部并返回其数量。
  `unique(values)` 把每组相邻等值项的首项移到前缀并返回前缀长度。
  两者都原地交换，保留所有元素的所有权，不保证后缀顺序。
  变更后从所有者重新取得切片。
- `merge(left, right, emit)` 按升序逐个交付元素指针，相等时左侧优先。
  两个输入须已升序，回调不得保留指针或改变排序依据。相同调用形式的
  `set_union`、`set_intersection`、`set_difference` 按多重集处理。
  若某键在左右输入中出现 m 和 n 次，输出次数分别为 max(m,n)、min(m,n)
  和 max(m−n,0)。这些操作均线性扫描，不分配输出存储。

### 排序、堆与扫描

所有重排都作用于原存储，旧元素视图失效。`sort`、`sort_by` 稳定排序，
`sort_unstable` 不保证稳定。`nth_element(view.ref, index)` 接收具名切片的
指针，按升序把第 index 项放到对应位置并返回指向它的借用，越界返回 null。
`partial_sort(values, count)` 用有界最大堆选出最小的 count 项，前缀升序，
不要求后缀有序。超长请求不改动输入，返回 null。

`make_heap` 原地建最大堆，`is_heap` 检查堆序。`push_heap` 需要除末项外
的前缀已成堆。`pop_heap` 把最大项移到末尾，剩余前缀仍成堆，切片长度不变。
`sort_heap` 将最大堆排为升序。空堆和单元素堆均无需调整。

`reverse` 反转，`rotate(values, mid)` 左旋 mid 项，`inplace_merge(values, mid)`
稳定合并相邻的两个升序段。mid 超过长度时返回 null。`stable_partition`
保留两侧的相对顺序，返回真前缀长度。后两种稳定重排都按段旋转，
常量额外空间，最坏需要二次方次移动。

`inclusive_scan(values, combine)` 从首项开始累积。`exclusive_scan(values, initial, combine)`
将每一步的旧累积值写回并处理当前项。`adjacent_difference(values, combine)`
保留首项，后续传入当前和前一个原始值。三者按下标递增原地处理可复制元素。
`transform_reduce(values, initial, transform, reduce)` 逐项借用、映射并左折叠。
`inner_product(left, right, initial)` 左结合累加乘积，长度不同返回 null。

### 整数与离散算法

`midpoint` 向零取整并避免加法溢出。`ceil_div`、`floor_div` 分别向上、向下取整，
除零和有符号溢出返回 null。`isqrt`、`ilog` 向下取整，负数开方、非正真数或
小于 2 的底数返回 null。上述函数接受各宽度整数，`ilog` 的结果下标类型为 u32。

`gcd`、`lcm`、`factorial`、`binomial` 接受无符号整数。后三个函数在结果
超出原类型范围时返回 null。约定 gcd(0,0) 为 0，0! 为 1，k > n 时组合数为 0。
`extended_gcd(a, b)` 用 i128 中间值处理 i64 输入，返回满足
a·x + b·y = g ≥ 0 的 (g, x, y)。`is_prime` 对 usize 做试除判定。
`prime_factors(n, emit)` 对正 usize 试除，按从小到大的顺序逐个交付质因数，
保留重复项。输入 1 时成功且不调用回调，输入 0 时返回 null。
试除最坏需要 O(√n) 次检查，适合小整数。

`next_permutation`、`prev_permutation` 原地按字典序前进、后退一步，
到达边界时保持原序列并返回 false。`next_combination(indices, n)` 要求下标
在 0..n 内严格递增，非法或已穷尽时返回 false 且不写入。
`combinations<K>(n)` 逐项生成 `Array<usize, K>`，K 为 0 时生成一次空组合。
`cartesian_product(left, right)` 按左侧优先顺序逐项交付两个元素的借用。
两种迭代均无需物化全部结果。

### 数值计算和有序统计

`lerp(a, b, t)` 对有限端点做线性插值。`horner(coefficients, x)` 接受从最高次
到常数项的系数。`kahan_sum(values)` 顺序累加并补偿舍入误差。空多项式与
空和为零。三者以及以下求根方法使用 f32 或 f64。

- `bisect(start, end, tolerance, steps, f)` 要求连续函数、递增区间和异号端点，
  端点恰好为零可直接返回。中点到两端的距离均不超过容差时收敛。
- `newton(initial, tolerance, steps, f, derivative)` 以函数值的绝对值为收敛标准。
  两种方法都检查精确零点，拒绝非有限输入或采样值、负容差、停滞和预算耗尽，
  失败返回 null。牛顿法在未收敛时遇到零导数也返回 null。

`quantile(sorted, numerator, denominator)` 在升序切片上借用下标为
⌊(len−1)·numerator/denominator⌋ 的元素。分子、分母为 u32。空输入、零分母
或分数超过 1 时返回 null。`median` 对应 1/2，偶数长度取较小的中间项。

### 匹配与子序列

`mismatch(left, right)` 返回首个不同位置。若一侧为严格前缀，返回较短长度，
完全相等时返回 null。以下函数的最后一个参数是调用方提供的 `Slice<usize>`。
在使用工作区前检查容量及其与输入的直接存储重叠，不满足时返回
`ScratchErr.TooShort` 或 `ScratchErr.Overlap`。比较期间元素的相等关系和顺序须稳定。

| 操作 | 所需槽数 | 结果 |
| --- | --- | --- |
| `prefix_function`、`z_function` | 输入长度 n | 写入最长真前后缀长度表、从每个位置起与前缀的最长匹配长度表，首项均为 0 |
| `find_subsequence` | 模式长度 | KMP 首次连续匹配的位置，空模式为 0，无匹配为 null |
| `edit_distance` | 右侧长度 | 单次插入、删除、替换代价均为 1 的编辑距离 |
| `longest_common_subsequence_length` | 右侧长度 | 最长公共子序列长度 |
| `longest_common_subsequence` | 左右长度之积 | 返回长度，工作区前缀写入左侧下标 |
| `longest_increasing_subsequence_length` | n | 最长严格递增子序列长度 |
| `longest_increasing_subsequence` | 2n | 返回长度，工作区前缀写入原序列下标 |

公共子序列与编辑距离用动态规划。仅需公共子序列长度时使用单行版本，
重建下标时使用完整后缀表。递增子序列通过二分定位各长度的最小尾项。
有多个最优解时只返回其中一个。

### 抽样

调用方提供 `draw(bound)`，应在 `0..bound` 中均匀抽取下标。越界返回
`SampleErr.InvalidDraw`，此前的交换或替换仍然生效。`sample(values, k, draw)`
按部分 Fisher–Yates 洗牌，把无放回样本放到前 k 个槽；k 超过长度时返回
`InvalidCount` 且不写入。`shuffle(values, draw)` 打乱整个切片。

`reservoir_sample(out.ref, next, draw)` 通过 `next() -> ?T` 单遍消费未知长度的
数据流，用已初始化的切片作为蓄水池。返回实际填充的前缀长度，替换或未选中的
值正常清理。容量为零时不调用两个回调。计数超过 usize 时返回 `CountOverflow`。

### 傅里叶变换与卷积

`fft(values)` 和 `ifft(values)` 原地变换 `Slice<Tuple<f64, f64>>`，每项按
实部、虚部排列。正变换采用负指数且不缩放，逆变换采用正指数并按长度归一化。
使用基 2 蝶形运算，时间 O(n log n)，额外空间 O(1)。空切片和单元素保持不变。
其余长度必须是 2 的幂，否则返回 null 且不修改输入。

`convolution(left, right, output)` 对两个实数 f64 切片直接计算线性卷积，
写入输出前缀并返回长度。任一输入为空时返回 0。否则需要 m + n − 1 个槽，
输出切片不得与任一输入重叠。写入前检查并返回 `ScratchErr.TooShort` 或
`ScratchErr.Overlap`。时间 O(mn)，额外空间 O(1)。

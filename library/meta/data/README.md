# 编译期数据

list.fl 将列表操作 impl 到 meta.List；object.fl 提供有序 Object 查询与编辑；integer.fl 提供编译期整数操作。List 的编译器绑定 normal-form 头仍在包根，避免更改公开 meta.List 身份。

## 列表的编译期相等协议

当元素 `T` 实现 `ComptimeEq` 时，`List<T>` 也实现该协议。`eq` 先比较
长度，再按索引顺序调用元素的 `eq`，遇到第一个不等元素立即返回；`ne`
复用协议的默认实现。空列表不调用元素方法，长度不同也不比较元素。

比较使用两份输入快照，不按编译器内部表示比较元素，也不绕过用户定义的
相等关系。嵌套列表通过同一条泛型实现递归比较；元素协议缺失时拒绝调用。
元素比较的错误和副作用遵循普通 comptime 调用规则，不因比较而被隐藏。
当元素 `T` 实现 `ComptimeHash` 时，`List<T>` 同样提供 `hash`。相等与哈希
分别要求各自的元素协议；仅有相等实现不会隐式获得哈希能力。

```flurry
comptime fn same_lists() -> bool {
    let first: List<Integer> = [1, 2];
    let second: List<Integer> = [1, 2];
    first.eq(second) and not first.ne(second)
}
```

列表哈希使用 FNV-1a，先输入列表标记字节 76，再按索引顺序输入每个元素
的 u64 哈希（固定八字节，小端）。空列表只包含标记，每个元素方法恰好调用
一次；输入使用快照，元素方法修改接收者不会修改原列表。编码不依赖 target
位宽，也不截断列表长度。嵌套列表通过相同协议组合。

相等元素必须提供相同的哈希，这是元素协议的责任。列表保留这一契约，
但不消除元素哈希碰撞；缓存键仍须调用 `ComptimeEq` 判断相等。哈希调用的
失败和预算耗尽正常传播，不转为某个默认摘要。

协议调用准备不可变输入快照时，已共享的列表载荷按实际克隆工作计费，不再
重复收取整个展开载荷的复制费用。展开后的表示大小、深度和元素域仍须检查；
相等与哈希函数实际遍历的内容照常计费，缓存的结构依赖比较也不因此降为
常数成本。首次检查和写入后重新建立摘要仍需查看载荷。

`str` 和 `Symbol` 的不可变文本也共享字节存储，输入克隆按共享引用计费；
文本长度仍计入完整表示大小限制。此优化不提供文本相等证据，不改变库的
`ComptimeEq`／`ComptimeHash`：内容比较和摘要计算仍按实际工作消耗预算。

## 可选值与错误限定值

`ComptimeOptionalOps` 与 `ComptimeErrorResultOps` 已采用 `pure comptime trait`，
成员无需逐项标注 phase。方法仍显式声明 `comptime fn`；接口限定不承诺无副作用。
它们与 builtin 的 runtime 协议保留相同方法名，且拥有各自独立的接口身份。

泛型约束同时提供两份接口时，comptime 正文优先选择仅限 comptime 的接口，
runtime 正文采用普通接口；显式 `.as(Trait)` 保留指定来源。具体接收者的自动
可见接口搜索已接通，可以直接调用这里的可选值与错误限定值方法；泛型 impl 的
接口实参从接收者推导，并继续检查完整实现契约。
真实 sysroot 用例见 `development/examples/sysroot-qualified-phases.fl`。

## 前缀累积

`values.scan(initial, combine)` 返回依次处理每个元素后的状态；
`values.scan_exclusive(initial, combine)` 返回处理每个元素前的状态。
两者都产生与输入等长的列表，并从左到右对每个元素调用一次 comptime 回调。
空输入返回空列表，不调用回调；exclusive 的最后一次回调也会执行，错误和副作用不会被丢弃。

```flurry
use meta.List;

comptime fn offsets() -> List<Integer> {
    let sizes: List<Integer> = [4, 8, 1];
    sizes.scan_exclusive(0, |offset, size| offset + size)
    -- [0, 4, 12]
}

comptime fn ends() -> List<Integer> {
    let sizes: List<Integer> = [4, 8, 1];
    sizes.scan(0, |offset, size| offset + size)
    -- [4, 12, 13]
}
```

累积状态的类型可以与元素类型不同，例如将 `List<Type>` 扫描为一系列逐步增长的
`List<Type>`。输入在开始遍历时取值快照；回调改写调用者的列表不会改变本轮遍历。
输出按普通值快照规则保存，替换累积值不会改写之前的结果；不额外深拷贝指针指向的存储。`Type` 元素保留其
normal-form 身份，不展开生成函数的头。

当前实现复用 `push`，每次追加仍进行完整表示检查；不承诺线性构造成本。

## 相邻项去重与有序性检查

`values.dedup_by(equivalent)` 保留每个相邻组的第一个元素。比较器接收
“最后保留的元素、当前候选元素”，每个候选恰好比较一次；被移除的元素不会
替换组代表。非相邻的重复项仍保留，需要全局去重时可先按相应顺序排序。
比较器也可以表达非传递的分组条件，此时结果严格遵循上述代表选择规则。

`values.is_sorted_by(less)` 使用与 `sorted_by` 相同的严格比较器，依次检查
`less(当前项, 前一项)`，第一次返回 true 时立即判定无序，不再调用后续比较。
相等元素可以连续出现。空列表、单元素列表不会调用比较器，且都视为有序。

```flurry
comptime fn distinct_sizes() -> List<Integer> {
    let sizes: List<Integer> = [8, 4, 8, 4, 1];
    let sorted = sizes.sorted_by(|left, right| left < right);
    sorted.dedup_by(|left, right| left == right)
    -- [1, 4, 8]
}
```

两种操作都先取得输入快照，回调副作用不改变本次遍历范围。错误原样传播，
不会作为比较结果使用；特别是 Type 相等性求解得到 Unknown 时，不得把它
当作不等而继续去重。保留的 Type 元素不会展开 normal-form 头。

`is_sorted_by` 至多比较 n−1 次；`dedup_by` 对非空输入恰好比较 n−1 次。
去重输出仍复用现有 `push` 的完整表示检查，不承诺线性构造成本。
真实 sysroot 用例位于 `development/examples/sysroot-meta-lists.fl`，同时覆盖
有状态比较器、输入快照、排序组合与不调用回调的边界。

## Object 依赖函数值

`get<T>` 与 `value<T>` 的底层绑定使用普通依赖函数签名：先传入显式
`comptime T: Type`，结果为 `?T`。同一函数值可以保存在列表中或传给
高阶函数，再以不同的 `T` 调用。键不存在或元素域不匹配时返回空值；
位置越界仍使 invocation 失败。实现不为这两个操作增加 VM callable 类别。

`appended<T>` 与 `replaced<T>` 的底层绑定同样先接收显式 `T`，载荷参数的
类型为 `T`，结果分别为 `Object` 与 `!DataErr Object`。高阶调用、别名和容器中的函数值均使用普通
参数检查；不会将载荷擦除为 Any。公开方法由库转交类型输入，继续保留
重复键、异构载荷和旧值快照；`replaced` 越界返回 `DataErr.IndexOutOfBounds`。

独立 comptime 函数在 engine 中完成调用，供 runtime 使用的结果再进入
IIR。带有尚未绑定的 comptime 输入的通用函数体不是完成实例，不能直接
将其当作 IIR 可执行函数。相关验收覆盖源码解释、字节码调用，以及完成
结果进入 runtime 实例的路径。

## Object 区间编辑

`object.sliced(start, end) -> !DataErr Object` 返回半开区间 `[start, end)` 内的条目。
`object.replaced_range(start, end, replacement) -> !DataErr Object` 用 replacement 的全部条目替换该区间。
索引是精确 Integer，必须满足 `0 <= start <= end <= object.len()`；
负数、逆序和越界均返回 `DataErr.IndexOutOfBounds`，与现有 Object 单项纯编辑一致。
长度位置上的空区间合法；空区间替换用于插入，空 Object 替换用于删除。

```flurry
comptime fn edit_fields() -> !DataErr Object {
    let fields: Object = {name: char, enabled: bool, name: Symbol};
    let selected = fields.sliced(1, 3)!;
    selected.replaced_range(0, 1, {count: usize, char})
    -- 顺序为 count: usize、无名 char、name: Symbol。
}
```

条目的名字、声明顺序、完整值与类型身份一起保留。重复键不会合并；`get`
仍只检查最后一个同名条目，不因其类型不匹配而回看此前条目。可选值的层次、
Type 的 normal-form 头和嵌套 Object 也不会因区间编辑而改变。
两个输入均保持快照，失败不会部分写回；实参按普通调用规则求值一次，
提前 return 跳过编辑，已执行的实参副作用不回滚。

切片使用受预算约束的 Object 操作，替换由切片与 concat 组合实现；结果是值，
不是可写视图，不承诺常数时间或零拷贝。真实 sysroot 用例在
`development/examples/sysroot-meta-object-methods.fl`。

## 精确 Integer 运算

任意精度 `Integer` 的操作直接定义为固有 comptime 方法，不经机器整数转换：

- `value.div_trunc(divisor)`、`value.rem_trunc(divisor)` 向零截断，余数与被除数同号或为零。
- `value.div_euclid(divisor)`、`value.rem_euclid(divisor)` 满足
  `value == quotient * divisor + remainder` 与 `0 <= remainder < divisor.abs()`，
  除数可正可负。两种除法的零除数都使 invocation 失败。
- `value.abs()` 精确取绝对值，没有固定宽度整数最小值溢出问题。
- `value.gcd(other)` 返回非负最大公约数，`gcd(0, 0) == 0`。
- `value.lcm(other)` 返回非负最小公倍数，任一输入为零时返回零。
- `value.to_usize()` 和 `Integer.from_usize(value)` 使用所选目标的位宽；
  转窄仍拒绝负数和越界值，不截断、不使用编译器宿主位宽。

```flurry
pure comptime fn padded_size(size: Integer, alignment: Integer) -> Integer {
    -- Explicit ceiling division for a positive alignment, including negative size.
    -(-size).div_euclid(alignment) * alignment
}

pure comptime fn common_period(a: Integer, b: Integer) -> Integer {
    a.lcm(b)
}
```

`meta.div_trunc`、`meta.rem_trunc`、`meta.to_usize` 和 `meta.from_usize`
保留为既有入口。这些方法不改变 `/` 或 `%` 的舍入规则，也不把 Integer
隐式降为固定宽度值。gcd 使用普通 comptime 循环，lcm 先除后乘；它们与其它
库函数一样受工作预算约束。完整 sysroot 示例见
`development/examples/sysroot-meta-integers.fl`。


## Object 逐条遍历与变换

Object 是有序的异构条目集合。`foreach`、`fold`、`filter` 和 `flat_map`
的回调每次接收一个长度为 1 的 Object，保留该条目的可选名字、完整值域和值。
可以继续使用 `entry.key(0)`、`entry.EntryType(0)`、`entry.value<T>(0)`
观察它；不会把所有值抹成 Any，也不会按键合并重复条目。

- `object.foreach(visit)` 按顺序访问每个条目，丢弃回调的 void 结果。
- `object.fold(initial, combine)` 将上次累积值和当前条目交给 combine，返回最终累积值。
- `object.filter(pred)` 保留 pred 返回 true 的完整条目，保持顺序。
- `object.flat_map(transform)` 按顺序拼接每次返回的 Object，允许删除、替换或展开条目。

```flurry
comptime fn fields_only(description: Object) -> Object {
    description.filter(|entry| {
        (entry.key(0) matches _?) and entry.EntryType(0) == Type
    })
}

comptime fn Schema() -> Type {
    let fields = fields_only({ready: bool, note: "metadata", count: u32});
    let draft = meta.StructBuilder.from_object(fields, .name = .Packet) match {
        value! => value,
        error _ => return bool,
    };
    draft.Build()
}
```

每个条目调用回调一次；空输入不调用回调，fold 原样返回初始累积值。
遍历开始时固定输入快照，因此回调重新赋值调用者的 Object 不改变本轮范围。
回调环境在各次调用间保留，副作用按条目顺序发生；异常、预算耗尽和非法查询
直接传播，不转成 false 或空 Object，也不回滚已发生的回调副作用。

filter 保留的是原条目，不是回调对参数局部副本的修改。flat_map 拼接的是返回值，
不会去重键、重排字段或隐式拆开可选值。需要进一步筛选的重复键仍逐条可见；
生成定义是否具有合法字段名和表示由 Build 检查。

这些方法以 `sliced`、`concat` 和普通 comptime 控制流实现，仍进行完整的表示检查，
不承诺线性构造成本。真实 sysroot 示例为
`development/examples/sysroot-object-traversal.fl`，包含异构数据、回调状态、
空输入、normal-form Type 身份，以及从筛选后的描述生成并使用 runtime struct。

## List 安全索引查询

`values.get(index)`、`values.first()` 和 `values.last()` 返回 `?T`，是 List
的固有 `pure comptime` 方法。get 的有效范围是 `0 <= index < length`；负数、
长度位置及更大的索引返回 null。first/last 对空列表返回 null，对非空列表返回
首／末元素。索引使用精确 Integer，超出机器整数范围的值也按边界比较处理。

```flurry
comptime fn first_size() -> Integer {
    let sizes: meta.List<Integer> = [4, 8, 16];
    sizes.first().unwrap_or(0)
}

comptime fn has_null_element() -> bool {
    let values: meta.List<?Integer> = [null];
    values.get(0) match {
        element? => element matches null,
        null => false,
    }
}
```

查询仅增加一层可选性；已有 null 元素仍是“查到了一个 null”，不会变成越界。
结果是普通值快照，修改返回的嵌套 List 不改变原列表；Type 元素保留完整的
normal-form 身份。方法不构造源码指针或可写元素视图。

接收者和索引遵循普通调用求值次序。索引表达式只求值一次；若它改写接收者
所在槽位，方法从更新后的槽位读取。索引表达式本身的错误、预算耗尽及非法表示
仍传播，只有已求得索引的越界被转换为 null，不把任意 invocation 失败吞掉。
真实 sysroot 用例 `development/examples/sysroot-meta-lists.fl` 覆盖空值层次、
超大正负索引、嵌套快照与 Type 身份。

## 编译期文本查询

`ComptimeTextBytes` 为 `str` 提供 `starts_with(prefix)`、`ends_with(suffix)`、
`find(needle)` 和 `contains(needle)`。通过 meta.prelude 默认导入，在 comptime
上下文与已有的 `byte_length`、`byte` 一样使用普通方法调用。

```flurry
pure comptime fn crab_offset() -> ?u64 {
    "é🦀a".find("🦀")
    -- 2：UTF-8 字节偏移，不是字符序号。
}

pure comptime fn is_directive(line: str) -> bool {
    line.starts_with("@") and line.contains(":")
}
```

find 返回第一次精确匹配的位置，未找到返回 null；空 needle 总在位置 0 匹配，
包括空接收者。空 prefix/suffix 总是匹配。操作区分大小写，不做 Unicode
规范化，因此预组字符与组合字符序列不自动相等。输入及实参沿用普通 comptime
调用和值引用语义，不构造指针，也不修改文本。

实现通过既有字节查询、普通循环和检查过的边界条件组合；find 的最坏比较次数
为 `(n - m + 1) * m`（`0 < m <= n`），不承诺线性搜索成本。循环与辅助方法
遵循正常 invocation 工作预算，失败不会伪装成“未找到”。这些新增方法本轮仅
提供 comptime 接口；runtime 文本借用及资源验证仍需独立实现。

真实 sysroot 用例 `development/examples/sysroot-qualified-methods.fl` 覆盖
默认可见接口与编译期查询结果在 native 测试中的使用。隔离测试同时比较字节码
与参考执行，覆盖 UTF-8、空输入、重叠匹配、未找到及实参仅求值一次的顺序。

本阶段验证（工作目录 `/home/fin/luna`，均退出 0）：

- `python3 -B development/check.py --timeout 900 -- test -p luna --test comptime_text_search --test text_bytes --test comptime_bytecode_observations`：
  9 项通过；`/tmp/luna-tools-uvv5uysr/result.json`。
- `python3 -B development/library_check.py --stage sysroot-qualified-methods --timeout 300`：
  真实 sysroot 编译及 native 测试通过；`/tmp/luna-library-rvnsqkdf/summary.json`。
- `cargo fmt --all` 经 `development/command.py` 执行通过，
  `/tmp/luna-tools-swax6so5/result.json`；`git diff --check` 通过。

## Integer 的编译期相等与 hash

`Integer` 实现默认 meta prelude 中的 `ComptimeEq` 和 `ComptimeHash`。
`value.eq(other)`、`value.ne(other)` 比较完整的任意精度数值；`value.hash()`
返回 u64。接口只用于 comptime，不为 Integer 引入 runtime 表示。

```flurry
comptime fn same_key() -> bool {
    let first: Integer = 1606938044258990275541962092341162602522202993782792835301376;
    let second = first + 1 - 1;
    first.eq(second) and first.hash() == second.hash()
}
```

hash 使用 FNV-1a：先输入符号字节（非负为 0，负为 1），再输入绝对值的
小端字节，不保留高位零；数值零仍有一个零幅值字节。因此相等数值不受
字面量进制、宿主机器或目标位宽影响，缺少 target 配置也可以计算。
编码覆盖完整幅值，不经 usize 或固定宽度整数截断。

它复用 str／Symbol 的字节混合步骤；原有文本和 Symbol hash 数值不变。
碰撞仍须通过相等比较判定，hash 不是类型等价证据或密码学摘要。循环、
任意精度除法和转换都消耗普通 invocation 预算；预算失败继续传播。

真实 sysroot 验收：
`python3 -B development/library_check.py --stage sysroot-hash`。

## 可选类型的编译期相等

`?T` 在 `T :- ComptimeEq` 时实现 `ComptimeEq`，通过默认 meta prelude
使用 `eq`／`ne`。两个 null 相等，只有一个 null 时不等；两边都存在时调用
载荷的 `ComptimeEq`，不以存储结构相等替代用户协议。嵌套可选类型逐层比较。

比较使用值快照；载荷方法修改自身不会修改原可选值。空值分支不调用载荷
协议，已执行的载荷方法失败则正常传播。仅有 runtime 相等实现不足以获得
这项 comptime 能力。

真实 sysroot 的 `development/examples/sysroot-hash.fl` 包含自定义载荷和
嵌套可选类型的调用验收。

`?T` 在 `T :- ComptimeHash` 时也实现 `ComptimeHash`。摘要使用 FNV-1a，
空值只输入字节 0；存在时先输入字节 1，再输入载荷协议返回的 u64 摘要的
八个小端字节。嵌套可选值逐层编码；载荷方法只调用一次，空值不调用。
它与列表复用摘要混合函数，不依赖 target 位宽或载荷存储。列表原有摘要
保持不变。相同摘要不能代替 `ComptimeEq` 比较；runtime 对应协议由 builtin 提供独立实现。

## 单错误类型的编译期相等与 hash

`!E T` 在 T、E 都实现相应协议时提供 `ComptimeEq`／`ComptimeHash`，
由默认 meta prelude 发现。成功与错误分支不相等；两个成功值调用 T 的
相等协议，两个错误值调用 E 的相等协议。交叉分支不调用载荷比较。

Hash 使用 FNV-1a，成功分支输入字节 0，错误分支输入字节 1，随后混合
对应载荷摘要的八个小端字节。比较与 hash 均保留输入快照，载荷失败继续
传播；摘要碰撞仍需比较。这些实现不把错误结果改成库枚举，也不改变 ABI。

当前实现针对一个错误类型 E；多标签错误行的逐标签协议派发仍未交付。
runtime 对应协议由 builtin 提供独立实现。真实 sysroot 验收位于
`development/examples/sysroot-hash.fl`。

## 列表的编译期全序

`List<T>` 在 `T :- ComptimeOrd` 时实现 `ComptimeOrd`，复用元素的 `cmp`
和协议提供的 `lt`／`le`／`gt`／`ge`。比较两份固定快照的公共前缀，按索引
递增调用元素比较；第一个非 equal 结果立即返回。公共前缀全部相等时才比较
长度，短者在前。因此 `[2]` 大于 `[1, 2]`，而 `[1]` 小于 `[1, 2]`。
嵌套列表通过同一泛型实现递归比较。

每个访问到的元素对调用一次 `cmp`，空的公共前缀不调用元素方法。接收者和
另一输入的元素修改只影响比较所用的快照。比较失败正常传播；失败之前已
发生的外部效果不回滚。实现不会用字段表示、hash 或 PTC 替代用户的比较。
用户协议负责保证 cmp 的全序性质，以及 equal 与 ComptimeEq 的一致性。
仅实现相等的元素不能获得列表排序，即使列表为空也需要满足排序约束。

真实 sysroot 验收 `development/library_check.py --stage sysroot-comptime-ordering`
包含列表的列表排序；输入列表保持原顺序。

## 编译期映射与集合（`Map<K, V>` 与 `Set<T>`）

`map.fl` 与 `set.fl` 在 `meta` 根路径及 `meta.prelude` 中提供 `Map<K, V>`、
`MapEntry<K, V>` 与 `Set<T>`。方法全部遵循 comptime 值引用 `self` 语义（不使用
任何指针或 `.ref`/`.*`）：

- `Map<K, V>`（键按 `K :- ComptimeEq` 比较）保留首次插入顺序：`insert` 在更新已有
  键时原地替换值并返回旧的 `?V`，`remove` 按顺序移除并返回被删除的值，`insert_all` /
  `merged` / `keys` / `values` / `entries` / `contains_key` / `get` / `clear` 完整
  覆盖常用映射操作。支持 `Type` 等仅实现 `ComptimeEq` 的键类型并保留 normal-form
  身份。
- `Set<T>`（按 `T :- ComptimeEq` 去重）支持 `from_list`、`insert`、`remove`、`clear`、
  `contains`、`to_list`、`union_with`、`intersection`、`difference`、`is_subset`、
  `is_superset`、`is_disjoint`。
- 两者均实现与插入顺序无关的 `ComptimeEq`；当键/值（或元素）实现 `ComptimeHash`
  时，通过交换律 XOR 混合实现与插入顺序无关的 `ComptimeHash`（分别使用标记字节
  77 与 83 混合元素个数）。

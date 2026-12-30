# 0464 8 KiB 字节数组使 Stage-0 产生约 3.8 MB 机器码

在 Grand Challenge 的三分配器测试中，ALG-011 和 ALG-014 各自用
`Array<u8, 8192>.from_repeat(0u8)` 提供固定缓冲区。两个算法的逻辑摘要在
x86_64 和 QEMU aarch64 一致，代码体积主要来自数组的构造和按值交付。

[独立样例](repro.fl) 只构造数组并读取末元素。基线为 `05d9d21f` 的 sysroot，
Stage-0 的 SHA-256 前缀为 `6f8d6b22b426`。在仓库根目录执行

```sh
sed 's/8192/1024/;s/8191/1023/' issues/0464-stage0-large-by-value-arrays-inflate-machine-code/repro.fl >tmp/small.fl
for file in tmp/small.fl issues/0464-stage0-large-by-value-arrays-inflate-machine-code/repro.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        build "$file" --opt-level 0 --sysroot library --cache-dir tmp/issue-cache -o tmp/array-sample
    readelf -WS tmp/array-sample | grep ' .text '
    nm -S -t d --size-sort tmp/array-sample | tail -6
done
```

| x86_64，-O0 | .text 字节 | VariadicArrayBuffer.into_array 字节 | 峰值 RSS MiB |
| --- | ---: | ---: | ---: |
| 1024 字节 | 471224 | 141183 | 143 |
| 8192 字节 | 3827672 | 1135743 | 244 |

两次构建都退出 0。大样例中 `into_array` 序言先保存六个寄存器，
再执行 `subq $0x27fc8, %rsp`，随后连续按单字节从参数栈加载并回存。
同一 8192 字节样例用 `--opt-level 2` 构建时，16.8 秒后进程树
RSS 达到 6270 MiB，超过 6144 MiB，harness 以 137 中止。尚无该级的产物。

在包含完整挑战逻辑的二进制中，单个 `into_array` 实例占 x86_64
的 1135743 / 4929905 字节，aarch64 的 2500584 / 9511612 字节。
建议检查大聚合参数和返回值在 LLVM 降低前后的表示是否按元素展开。
验收应同时看函数体大小、编译峰值和栈帧，保证按值移动、部分初始化清理和析构顺序不变。

## 测试工作区的影响

在 `f4fcd08f` 前后，以相同 Stage-0 运行 `run_matrix.py --scope stage0 --available`，
将固定分配器的外部字节区改为等长的运行期缓冲区。两包标准输出保持逐字节一致。
六项字符串挑战的 x86-64 代码段由 6687527 缩到 2173095 字节，
小波矩阵由 4748675 缩到 922067 字节。该改动只影响测试底座。
本目录仍保留按值交付定长数组的独立复现，编译器的代码膨胀问题未解决。

### 挑战包重复构造流式状态的体积

固定 x86-64 Stage-0 的 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。
在 `e83094fb` 的 `gc_ds_succinct_text` 入口中，八个挑战各创建独立的
`TraceDigest`。将单个 u64 的摘要计算提取为共用运行期函数 `report_word`，
仍对各项分别初始化流式状态、检查编译期摘要、输出同一行。

| x86-64 默认构建 | 入口函数 | 共享函数 | 整个 .text |
| --- | ---: | ---: | ---: |
| 每项在入口构造 | 125136 | 无 | 2985903 |
| 共用运行期函数 | 4398 | 16845 | 2882015 |

在两个版本的仓库根目录分别指定新的输出目录 `OUT`，以同一编译器运行。

```sh
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --scope stage0 --case DS-26 --out "$OUT"
nm -S -t d --size-sort "$OUT/gc_ds_succinct_text-x86_64-stage0/suite" | grep -E 'N4_mainG0|N11_report_word'
```

包内八项输出逐字节一致，代码节缩小 103888 字节。该对照只说明重复生成的代价，
尚不能判断构造、复制和清理各占多少。另见[控制台输出体积](../0465-stage0-console-format-instances-inflate-machine-code/README.md)。

### DS-45 通过 Vec 交付固定页

`b5f0395f` 使用上节的 Stage-0。[PageFrame](../../tests/grand_challenge/gc_ds_storage_logic/src/ds_45/codec.fl)
按字节压紧，页头、4064 字节页体与校验和共占 4096 字节。页格式需要保留这个尺寸。
同一个 x86-64 原生产物中，`VariadicArrayBuffer.into_array` 占 562983 字节。
另有 7 个按值传递页的函数共占 1590837 字节，约为整个代码节 7313071 字节的 21.75%。

| 操作 | 实例数 | 各函数机器码字节 |
| --- | ---: | --- |
| Vec.try_push | 3 | 228367、228412、228412 |
| Vec.push_reserved | 3 | 227880、227888、227888 |
| raw.write | 1 | 221990 |

三个 try_push 的序言均先保存六个寄存器。默认分配器随后从 rsp 减去
0xdef8（57080 字节），另两者减去 0xdf08（57096 字节）。随后可见以 8 字节
间隔从参数栈逐一取字节到 al 并回写。这里只统计单个函数的序言，
没有把调用链栈深或运行耗时从机器码大小推算出来。
建议对照检查聚合参数的 ABI 分类和按值转移，覆盖数组作为压紧结构体字段的情形。

从仓库根目录设置 `OUT` 为新目录并执行

```sh
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --scope stage0 --case DS-45 --out "$OUT"
suite="$OUT/gc_ds_storage_logic-x86_64-stage0/suite"
nm -S -t d --size-sort "$suite" | awk '/N9_PageFrameG0/ && /N8_try_pushG3_|N13_push_reservedG3_|N5_writeG1_/{ print $2, $4; bytes += $2 } END {print bytes}'
objdump -d --no-show-raw-insn "$suite" | awk '/<.*N8_try_pushG3_.*N9_PageFrameG0_.*>:$/{n=12} n>0{print;n--}'
```

## 256 KiB 数组会使当前 Stage-0 进程异常终止

在 ALG-097 缩减栈池复现时，单独将原样例扩大到 262144 个字节即可复现。
x86_64 Stage-0 a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2，
下面的 `run` 在 42.95 秒后返回 245，luna-safe 报子进程退出 -11，
峰值 RSS 1661 MiB。未确定具体崩溃阶段。该规模不进入日常回归。

```sh
sed 's/8192/262144/;s/8191/262143/' issues/0464-stage0-large-by-value-arrays-inflate-machine-code/repro.fl > tmp/large.fl
ulimit -c 0
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
    --luna-bin target/grand-challenge/stage0 -- run tmp/large.fl \
    --sysroot library --cache-dir target/grand-challenge/inline-cache
```

## ALG-009 构造有界游走时的桶头传递

在同一 x86-64 Stage-0（a584a542）上比较两个干净快照。旧版
`Agenda` 内联保存 129 个桶头，随 `Walks` 一起按值交付。提交 `7e4d0d16`
将桶头改为由同一分配器一次性分配的可选索引向量，桶数和局部重分布规则保持不变。
构造两个队列各增加一次分配，逐分配点 OOM 测试覆盖这些请求。
同一改动还把缺失距离、邻接边和事件前缀改成可选值，因此下表是整体变化。

| 快照 | 默认分配器函数字节 | Arena 和固定分配器各自字节 | 默认序言减去的 rsp 字节 | 另两种序言各减去的 rsp 字节 |
| --- | ---: | ---: | ---: | ---: |
| `9997dcd2` | 151847 | 152479 | 64296 | 64296 |
| `0983e400` | 20672 | 21325 | 7864 | 7880 |

三份 `Walks.try_build` 合计减少 393483 字节。栈数字仅对应函数序言的一条固定减法，
不含保存的寄存器、动态调整或被调用函数。两次均匹配 ALG-009 原有金值。
当前变化改善了测试包的内存布局，大聚合值按值交付的通用降码问题仍需保留。

复查时令 OUT 指向对应矩阵输出目录。本次分别为
`target/grand-challenge/checkpoint142/matrix` 和 `target/grand-challenge/x86-147/matrix`。

```sh
f="$OUT/gc_alg_graph_flow-x86_64-stage0/suite"
nm -S -t d --size-sort "$f" | awk '/7_alg_009I5_WalksN9_try_buildG2_/{print $2,$4}'
objdump -d --no-show-raw-insn "$f" | awk '/<.*7_alg_009I5_WalksN9_try_buildG2_.*>:$/{n=16} n>0{if (/sub .*%rsp/)print;n--}'
```

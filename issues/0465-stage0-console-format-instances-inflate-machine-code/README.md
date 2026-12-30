# 0465 Stage-0 x86-64 每个控制台格式串实例额外生成约 85 KB 机器码

[最小程序](four.fl) 只输出四个单字符和一个换行，所有格式串都没有占位符。
保持四次调用和换行位置不变，只把四个字符统一成 `a`，默认构建的 `.text`
就减少 257392 字节。其中 257103 字节来自三个额外的 `write_console_tuple`
实例。默认和 `--opt-level 2` 下运行原程序都退出 0，标准错误输出 `abcd` 和换行。
这是代码体积问题，未观察到错误输出。

## 复现

Linux x86-64，Ryzen 9 9950X3D，sysroot 基线 `ab37bc19`，固定 Stage-0 的 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。
在仓库根目录执行，`S0` 指向该编译器。

```bash
S0="$PWD/target/grand-challenge/stage0"
console_luna() {
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        "$@" --sysroot library --cache-dir tmp/console-cache
}
four=issues/0465-stage0-console-format-instances-inflate-machine-code/four.fl
sed '/eprint("b")/d; /eprint("c")/d; /eprintln("d")/d' "$four" > tmp/console-one.fl
sed 's/"[bcd]"/"a"/' "$four" > tmp/console-same.fl
for name in one same four; do
    src=tmp/console-$name.fl
    if [ "$name" = four ]; then src=$four; fi
    console_luna build "$src" -o "tmp/console-$name-default"
    console_luna build "$src" --opt-level 2 -o "tmp/console-$name-2"
done
for level in 0 1 3; do
    console_luna build "$four" --opt-level "$level" -o "tmp/console-four-$level"
done
cmp tmp/console-four-default tmp/console-four-0
for file in tmp/console-{one,same,four}-{default,2} tmp/console-four-{0,1,3}; do
    echo "$file"
    size -A "$file" | grep '\.text'
    nm -S -t d --size-sort "$file" | grep -E 'write_console_tuple|write_fmt_tuple_impl|ConsoleLineWriterN6_std'
done
console_luna run "$four"
console_luna run "$four" --opt-level 2
```

所有构建均退出 0。默认产物和显式 0 级产物逐字节相同。下表统计 ELF
代码段和 `nm` 符号大小，单位为字节。

| 调用 | 优化级别 | .text | write_console_tuple 实例数 × 单体大小 |
| --- | --- | ---: | ---: |
| 一次 | 默认 | 230280 | 1 × 85701 |
| 四次同串 | 默认 | 230328 | 1 × 85701 |
| 四次异串 | 默认或 0 | 487720 | 4 × 85701 |
| 四次异串 | 1 | 184073 | 4 × 44954 |
| 一次 | 2 | 105255 | 1 × 45239 |
| 四次同串 | 2 | 105338 | 1 × 45239 |
| 四次异串 | 2 或 3 | 241146 | 4 × 45239 |

## 定位

```bash
console_luna dump tmp/console-one.fl --emit llvm --max-lines 100000 > tmp/console-one.ll
grep -A32 'define .*write_console_tuple' tmp/console-one.ll
for level in default 2; do
    file=tmp/console-four-$level
    symbol=$(nm "$file" | awk '/write_console_tuple/ {print $3; exit}')
    objdump -d --no-show-raw-insn --disassemble="$symbol" "$file" > "tmp/console-$level.asm"
    awk '/^ +[0-9a-f]+:/ {print $2}' "tmp/console-$level.asm" | sort | uniq -c | sort -nr
done
```

[write_console_tuple](../../library/std/fmt/arguments.fl#L257) 按编译期格式串特化，
运行时根据 `is_stderr` 选择 [ConsoleLineWriter](../../library/std/fmt/console.fl#L92)
的两个构造函数之一。两者都按值返回含 1024 字节内联数组的结构。
默认 LLVM IR 的两个分支分别调用返回 `{ [1024 x i8], i64, i1 }` 的函数，
汇合时用同类型的 `phi`，再整体 `store` 到局部变量并传址给格式化函数。

默认产物的第一个实例从 `0x16bb0` 开始，序言执行 `sub $0x1ce8,%rsp`。
两个分支和汇合块里都出现大量逐字节栈读写，例如 `mov 0x1412(%rsp),%al`
和 `mov %al,0x1000(%rsp)`。静态统计共有 12277 条 `mov`，两个分支运行时
只执行一个。直到偏移 85163 才调用 `write_fmt_tuple_impl`，本例该函数每个实例
仅 57 字节。大聚合值在 LLVM IR 中仍是整体，在生成的机器码中被拆成标量搬运。

优化能缓解膨胀。2 级下仍有 3058 条 `movzbl` 和 3050 条 `mov`，可见
`movzbl 0x7f7(%rsp),%eax` 和 `mov %al,0x3f7(%rsp)`。1 级与 2 级的总体积
差异主要来自两个共享构造函数，每个由 455 字节变到 28651 字节。
编译期格式串产生独立实例符合特化语义，逐实例重复的大聚合搬运在优化后依然存在。
可结合[大数组按值传递用例](../0464-stage0-large-by-value-arrays-inflate-machine-code/README.md)检查按目标地址直接构造、
大聚合返回与控制流汇合的降码。此次没有测试 Stage-1、其他架构或发布模式。

# Stage-1 max-opt 在 -O 1 至 -O 3 下按字符创建目录

**状态**　可复现，待修复。Linux x86-64，源码 `e38d7ca44`，Stage-1 来自
`target/bootstrap-28df3b8bc/stage1`，SHA-256 为
`33b832e05cabc09eff4497f8fba43566e1f2b2551241273c45c90fe4a05bee75`。

调用 `std.fs.create_dir_all("one/two")` 会额外创建四个目录。程序仍返回 0，
调用方无法通过返回值发现多余的文件系统写入。Lava 在普通用户权限下保存新文件时，
还会因尝试创建绝对路径的中间字符前缀（如 `/t`）而失败。

## 最小复现

在仓库根目录运行。每次编译用独立缓存，程序只在新建的临时目录中运行。

```bash
set -eu
stage1="$PWD/target/bootstrap-28df3b8bc/stage1"
d=$(mktemp -d)
cat > "$d/repro.fl" <<'EOF'
use std.prelude.*;

pub fn main() -> i32 {
    std.fs.create_dir_all("one/two")! {
        _ => return 31i32,
    }
    0i32
}
EOF
for opt in 0 1 2 3; do
    python3 -B development/luna_safe.py --luna-bin "$stage1" \
        --max-jobs 4 --timeout 120 -- build "$d/repro.fl" --sysroot library \
        --target x86_64-linux --cpu x86-64 --tune generic -Z backend=max-opt \
        --mode release-fast -O "$opt" --debug none -j 4 \
        --cache-dir "$d/cache-$opt" -o "$d/repro-$opt"
    mkdir "$d/run-$opt"
    echo "-O $opt"
    (cd "$d/run-$opt" && timeout 5 "$d/repro-$opt" && find . -type d | LC_ALL=C sort)
done
```

| max-opt 优化级别 | 进程退出码 | 新建目录（以运行目录为基准） |
| --- | --- | --- |
| `-O 0` | 0 | `one`、`one/two`，符合预期 |
| `-O 1`、`-O 2`、`-O 3` | 0 | `o`、`on`、`one`、`one/t`、`one/tw`、`one/two` |

## 定位证据

[create_dir_all](../library/std/fs/meta.fl#L676) 只应在分隔符或路径末尾执行建目录操作。
在 Lava 的原生 `-O 3` 产物中，用 `objdump -d -M intel --disassemble=create_dir_all`
检查循环，发现建目录操作前缺少对当前字节的分隔符判断。

用 Stage-1 编译带诊断开关的临时编译器，在 `-O 1` 下逐项对照。
默认开关生成的最小样例与原 Stage-1 产物逐字节相同。分别跳过内联、if-conversion
或内联前的死代码消除仍能复现。同时跳过
[内联前](../compiler-neo/driver/src/native_inline.fl#L137) 和
[主优化阶段](../compiler-neo/driver/src/native_inline.fl#L504) 的
`promote_stack_slots_to_ssa` 后目录集合正确。尚未确定具体哪一次变换或下游消费出错。

## Lava 回归范围

同一份 Copper Lava 在 `--mode release-fast -O 3 --cpu x86-64 --tune generic`
下的结果如下。表内为失败或出错的用例数。

| 构建 | 整机 / 25 | 插件 / 18 | LSP / 25 | 常规压力测试 |
| --- | ---: | ---: | ---: | --- |
| 原生 max-opt | 4 | 4 | 24 | `long_line` 退出 134 |
| 原生 max-opt，临时跳过两处 mem2reg | 3 | 1 | 1 | `long_line` 退出 134 |
| LLVM，full LTO，静态链接 | 0 | 0 | 0 | 7 项通过 |

跳过 mem2reg 仍有 Which-Key 顺序错误、Spectre 替换被排除的文件、
LSP 多处编辑未生效等问题。尚未证实这些现象与路径问题同源。
复验时需同时核对目录集合、文件内容和退出码，避免漏掉静默写错文件的情况。
现有回归入口为 [整机](../demos/copper/tests/accept.py)、
[插件](../demos/copper/tests/plugins.py)、[LSP](../demos/copper/tests/lsp.py)
和 [压力测试](../demos/copper/tests/stress.py)。

# 0380 大函数的验证摘要触发单块容量断言

在单个普通函数中增加相同的独立调用即可触发。下面用生成器缩短复现源，
生成的 Flurry 文件只含一个加法函数、一个连续调用它的函数和入口。

```sh
d=$(mktemp -d)
for count in 32 5462; do
    python3 - "$d/main.fl" "$count" <<'PY'
from pathlib import Path
import sys
Path(sys.argv[1]).write_text(
    'fn step(x: u32) -> u32 { x + 1u32 }\n'
    'fn run(x: u32) -> u32 {\n var k = x;\n'
    + ' k = step(k);\n' * int(sys.argv[2])
    + ' k\n}\npub fn main() { let _ = run(0u32); }\n'
)
PY
    timeout 120 ./target/release/luna check "$d/main.fl" --sysroot library --cache-dir "$d/cache" -j 4
done
```

32 次调用是对照。5462 次调用触发 Stage-0 的
`compiler/fcu/src/summary.rs:597` 断言，退出码为 101。

```text
summary_extra slice exceeds single chunk capacity (16384)
```

预期检查器应能存储该摘要，或在确有资源限制时返回正常诊断。
单块存储上限不应导致进程 panic。

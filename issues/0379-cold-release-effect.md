# 0379 冷缓存 release 构建报告的连接效应随重试消失

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `2844f1d1`

在 Linux x86-64 的 dev 90f22134c 上，从仓库根目录使用现有 Stage-0。
不需要预先运行工作区检查或测试。以下两次调用之间不改源码或参数。

```sh
d=$(mktemp -d)
for run in 1 2; do
    timeout 600 ./target/release/luna build compiler-neo/luna --release \
        --sysroot library --cache-dir "$d/cache" -j 4 -o "$d/tool"
    echo "$run $?"
done
```

第一次退出 1，在 `library/std/collections/vec.fl:373:30` 报 E7301。
诊断指出 `push_raw` 要求 `connect(value, self)`，超出 `push` 的
`outcomes` 上界。第二次退出 0，生成可执行文件。
另外两次分别在全新缓存中先跑过工作区检查和测试，也观察到第一次
release 构建失败、原命令重试成功。

同一输入的内存效应判定应当与缓存状态无关。这个复现尚依赖完整的
CLI 入口。单独构造嵌套向量、收集字符串切片、以及只调用一次
`DriverEngine.execute` 的独立程序均未复现。当前证据无法判断是哪条
路径产生了错误的摘要，不应据此删减内存效应检查或改变库契约。

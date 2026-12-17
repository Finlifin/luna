# 0377 消费迭代中提前返回导致析构崩溃

在 Linux x86-64 上，从仓库根目录运行下列命令。

```sh
d=$(mktemp -d)
./target/release/luna build issues/0377-consuming-loop-exit/main.fl --sysroot library --cache-dir "$d/cache" -o "$d/repro"
"$d/repro"
```

预期程序在遍历到第二项时返回错误，由调用者处理并退出 0。
Stage-0 构建成功，运行时收到 SIGSEGV（退出码 139）。
循环先将含有自有向量的第一项移入下一轮队列，随后从循环内提前返回。
同类工作队列的原生回溯经过外层向量、元素及内层向量的析构函数。

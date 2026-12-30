# 0448 显式传入运行时依赖分配器的闭包报同形 E2202

[显式实参](explicit.fl) 与 [推断实参](inferred.fl) 仅在第 28 行不同。
`example<A, alloc>` 在 `Holder` 内保存同一个 `Vec<u64, .A = A, .allocator = alloc>`，
通过绑定 owner 身份且禁止借用逃逸的 visit 回调取得指向它的指针。
传给 edit 的 A 和 alloc 来自容器声明处。两种写法应当得到同一类型，且返回更新后的值 1。

x86-64 Stage-0 对 explicit.fl 的 check 退出 1，在 `edit<A, alloc>(values)` 的
values 参数处报告 E2202，期望和实际都打印为 `*Vec<u64, A, _>`。
仅改为 `edit(values)` 后 run 退出 0，读取确为 1。
保留外层 go 对默认分配器与条件错误行的转发，同时保留 visit 的 owner 子句。
原例来自 DS-44 双副本写操作，复现本身只用 std。

从仓库根目录以固定副本复现，两个命令依次排队执行。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin target/grand-challenge/stage0 -- check issues/0448-explicit-allocator-in-callback-rejected-e2202/explicit.fl --sysroot library --cache-dir tmp/leftright-cache
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin target/grand-challenge/stage0 -- run issues/0448-explicit-allocator-in-callback-rejected-e2202/inferred.fl --sysroot library --cache-dir tmp/leftright-cache
```

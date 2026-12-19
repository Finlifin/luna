# 错误结果的指针匹配应原位借用活动载荷

```sh
./target/release/luna check issues/0419-borrow-error-result/repro.fl --sysroot library --no-cache -j 3
```

在 34e6745c8 使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`），成功模式报 E2236。
按作者确认的原位借用规则，`*!SmallErr i32` 的成功绑定为 `*i32`，
错误绑定为 `*SmallErr`。两个指针都来自原主语，不能把载荷移到临时局部。
该程序应通过检查并返回 42。此缺口影响 `Clone for !E T` 的安全实现。

[库迁移补丁](library.patch) 同时修改 `Clone for !E T` 的 `clone` 和
`clone_view`。两个方法都对 `self` 原位匹配，把活动分支的指针交给
相应的 trait 方法。移出到栈上再写回会改变返回借用指向的来源。

在隔离的仓库副本根目录执行 `git apply issues/0419-borrow-error-result/library.patch`。
先运行上面的用例，再检查六包 sysroot。应同时验证成功和错误路径，
包括拒绝声明了另一投影的返回值。当前 Stage‑0 尚不能用这份库构建 Stage‑1。

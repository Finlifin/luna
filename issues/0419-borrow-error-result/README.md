# 错误结果的指针匹配应原位借用活动载荷

```sh
./target/release/luna check issues/0419-borrow-error-result/repro.fl --sysroot library --no-cache -j 3
```

在 34e6745c8 使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`），成功模式报 E2236。
按作者确认的原位借用规则，`*!SmallErr i32` 的成功绑定为 `*i32`，
错误绑定为 `*SmallErr`。两个指针都来自原主语，不能把载荷移到临时局部。
该程序应通过检查并返回 42。此缺口影响 `Clone for !E T` 的安全实现。

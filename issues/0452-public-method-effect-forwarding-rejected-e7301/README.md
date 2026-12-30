# 0452 DS-18 · 带归属子句的公开方法转发触发 E7301

[复现](repro.fl) 与[对照](control.fl) 唯一差别是 `append` 是否为 pub。
`write` 转发给同一接收者的 `append`，两者都要求归属身份相等，
并使用同一个 `self.growing(alloc)` 声明分配器效应、接收者修改和列存储失效。
预期两者都能追加并读回 7。复现不需要范围树、句柄或者错误行消去。

在仓库根目录设置 S0 为固定 x86-64 Stage-0，SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for case in repro control; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0452-public-method-effect-forwarding-rejected-e7301/$case.fl" --sysroot library --cache-dir tmp/range/cache
done
```

公开版本退出 1，转发调用处两次报告 E7301，分别为 `read(env #1)` 和
`write(env #1)` 越界。私有版本退出 0，一项测试通过。
需检查公开方法的效应摘要如何在调用端代入归属及分配器环境，尚未确定失效阶段。
DS-18 的两个入口各自检查归属，向共同的私有更新逻辑传入已验证的版本根。

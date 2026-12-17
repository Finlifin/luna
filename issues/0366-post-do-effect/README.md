# 0366 — post do 闭包内的效应请求被误归入调用者

在仓库根目录使用已刷新 Stage-0 release 二进制执行

```sh
timeout 120 ./target/release/luna test issues/0366-post-do-effect/main.fl --sysroot library --cache-dir /tmp/luna-0366 --format concise
timeout 120 ./target/release/luna check issues/0366-post-do-effect/main.fl --sysroot library --cache-dir /tmp/luna-0366
```

`check` 退出 0。`test` 在生成测试函数 IIR 时退出 1，未执行测试。

```text
luna: error: fcu_iir lowering failed for `main.$test$268$80$handler`: (iir-error unverified-effect-obligation (inst 4) "effect operation DeclId(17918) is neither handled by an enclosing EffectHandle nor declared in unit.effect_row")
```

闭包签名已声明 `#record`，调用闭包的 `capture` 已安装 `record` 处理器。外层测试应无需暴露这个效应，且应能成功得到 `1u32`。声明序号会随编译会话变化。

# returns_only 尚未检查具名回调的外部留存契约

使用已导出 `builtin.returns_only` 的 sysroot 运行

```sh
./target/release/luna check issues/0418-result-only-callback/repro.fl --sysroot library --no-cache -j 4
```

Stage‑0（SHA256 前缀 `1e8cf1e43067`）返回 0。按已确认的高阶函数契约，
`returns_only(f)` 允许沿声明的结果路径传递实参依赖，但不允许留在
环境和外部存储中。公开函数 `retain` 声明了外部连接，即使其函数体
没有实际存储，调用方也不能证明要求，应报 E7306。将该声明的
`connect(p'cell, .external)` 换成 `read(p)` 后应接受。

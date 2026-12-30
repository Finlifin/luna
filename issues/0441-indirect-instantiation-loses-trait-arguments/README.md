# 0441 间接实例化时丢失 trait 参数

从 `gc_harness` 的状态机对拍缩减。泛型 `observe` 中 `T :- Machine<C>`，
`Trial<S, R>` 的实现又要求 `S :- Model<C, R>`。实例化时 `C = u8`、
`R = u64`，`Flag` 只有一个合法实现。四个程序都应调用该实现并通过断言。

在仓库根目录，以 Stage-0（SHA256 前缀 `6f8d6b22b426`）运行

```sh
for file in issues/0441-indirect-instantiation-loses-trait-arguments/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 90 --luna-bin "$S0" -- \
        test "$file" --sysroot library --cache-dir tmp/gc-cache
done
```

| 文件 | 调用形式 | 实测退出及诊断 |
| --- | --- | --- |
| repro.fl | 直接调用接收者方法 | 1，cannot realize selected trait member |
| qualified.fl | 显式指定接收者的 trait | 1，LLVM 发射 missing linked callee 0 |
| static_call.fl | 通过类型指定 trait 成员 | 1，LLVM 发射 missing linked callee 0 |
| carried.fl | 把 C 同时放到 Trial 的类型参数中 | 0，断言通过 |

`C` 由 `Machine<C>` 确定，未出现在 `Trial` 的字段或参数中不会使它失去绑定。
请检查嵌套实例化时从 impl 传到成员调用的类型参数和生成的被调函数依赖。

# 0368 — 字符串 match 合并可选分支时生成类型不一致的 LLVM PHI

在仓库根目录使用 Stage-0 release 二进制执行

```sh
timeout 100 ./target/release/luna check issues/0368-string-match-optional-join/repro.fl --sysroot library --cache-dir /tmp/luna-neo-w3-c
timeout 100 ./target/release/luna test issues/0368-string-match-optional-join/repro.fl --sysroot library --cache-dir /tmp/luna-neo-w3-c --format concise
```

`check` 退出 0，`test` 在执行测试之前退出 1。

```text
luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): PHI node operands are not the same type as the result!
  %str_match_res = phi { i1, i64 } [ zeroinitializer, %str_arm0_2 ], [ %call, %str_arm1_3 ], [ %call6, %str_arm2_4 ]
")
```

三个分支分别返回 null、Point、?Point，预期 Point 分支隐式提升为 ?Point 后统一返回。
仅将 `let result =` 改为 `let result: ?Point =` 后测试通过。

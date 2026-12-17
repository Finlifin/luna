# 0367 嵌套 packed.bit 字段读取生成非法 LLVM GEP

从仓库根目录使用 Stage-0 发布版复现。

```sh
./target/release/luna check issues/0367-nested-packed-field/main.fl --sysroot library --cache-dir /tmp/luna-0367 -j 1
./target/release/luna test issues/0367-nested-packed-field/main.fl --sysroot library --cache-dir /tmp/luna-0367 -j 1
```

期望读取第二个位字段得到 `true`。类型检查通过，原生测试的 LLVM 验证阶段失败。

```text
LLVM module verification failed (pre-opt): Invalid indices for GEP pointer type!
%ptr_fld1 = getelementptr inbounds nuw i8, ptr %ptr_fld, i32 0, i32 1
```

对照组将函数体改为 `{ let flags = row.flags.*; flags.ready }` 后，测试通过。
整数存储上的投影需要沿用位字段布局。

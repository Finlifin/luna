# 0467 Stage-1 在空入口的内置包签名检查阶段失败

在 `dev` 基线 `05d9d21f` 的 Linux x86-64 worktree 根目录运行。使用的 Stage-0
SHA-256 为 `6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`，
由它构建的 Stage-1 为 `3febb98ee9f472046ed98dbe5bf46c10d4cd8e417e8c5806e60184cf0be873bb`。

```sh
S0=/home/fin/luna/tmp/luna-arm64-s0
python3 -B development/luna_safe.py --timeout 720 --max-jobs 2 --min-avail-mib 10240 --luna-bin "$S0" -- build compiler-neo/luna --sysroot library --cache-dir tmp/gc-cache -j 2 -o tmp/gc-s1
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- build issues/0467-stage1-rejects-sysroot-signatures-on-empty-main/repro.fl --sysroot library --cache-dir tmp/gc-min/control -o tmp/gc-min/min-stage0
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin tmp/gc-s1 -- build issues/0467-stage1-rejects-sysroot-signatures-on-empty-main/repro.fl --sysroot library --backend tpde --opt-level 0 --cache-dir tmp/gc-min/cache -o tmp/gc-min/min
```

前两步退出 0。期望第三步也能链接只返回 0 的程序。实际退出 1，
共 21 个错误，其中 17 个 E2902、3 个 E4005、1 个 E2511。首个为
[builtin/bindings.fl](../../library/builtin/bindings.fl#L830) 的
`tuple_concat` 返回签名 `Tuple<.Es = LeftEs ++ RightEs>`。
另有 `meta/reflection/struct_init.fl:38` 空名称和 `std/text/utf8.fl:34` 签名诊断。
这些诊断是否来自同一根因尚未确定。

对 `gc_alg_strings` 的实际验收中，两个 Linux 目标上的 TPDE 0、max-opt 3 和 LLVM 2
均首先出现同一 E2902，尚未生成可比较的 Stage-1 程序。Stage-0 的 Linux x86-64 原生与
QEMU AArch64 可执行产物均通过五项金值比较。保留真实 sysroot 和全部六条失败结果。

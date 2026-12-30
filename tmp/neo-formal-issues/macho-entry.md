# AArch64 Mach-O 中重名的外部 _main

2026-12-30 复核确认。普通 Neo 与插入采集点的 Neo 都产生两个名字完全相同、地址不同的外部定义。按名字取第一个符号可能读到用户函数，按 LC_MAIN 启动则进入运行时包装函数。已复现的是符号歧义。实际进程启动和函数调用均成功。

## 最小反例

在仓库根目录使用未插入采集点的自举编译器。输入 [only-main.fl](only-main.fl) 只含返回 42 的 main。

```sh
python3 -B development/luna_safe.py --luna-bin tmp/release-010/luna-neo --timeout 300 --max-rss-mib 4096 --min-avail-mib 12288 --kill-avail-mib 6144 -- build tmp/neo-formal-issues/only-main.fl -Z backend=max-opt -O 1 -j 1 --target aarch64-macos --sysroot library --cache-dir formal/.lake/next/host/record-cache-macos -o formal/.lake/next/host/stock-only-main
llvm-nm -m formal/.lake/next/host/stock-only-main
llvm-objdump --macho --private-headers formal/.lake/next/host/stock-only-main
```

本机 LLVM 与 Darwin ARM64 真机的 nm -m 都报告两条 (__TEXT,__text) external _main，地址分别为 0x100000290 和 0x1000002b0。LC_DYSYMTAB 的 nextdefsym 为 2。LC_MAIN.entryoff 为 656，包装函数中的 bl 跳到第二个地址。真机 codesign --verify 成功，进程退出码为 42。

## 实现与验证边界

[运行时入口](../../compiler-neo/driver/src/native_rt.fl) 在 macOS 使用 _main。[Darwin 名称转换](../../compiler-neo/hydrate/src/macho64_emit.fl) 将 main 和 _main 都转为 _main。[链接器](../../compiler-neo/hydrate/src/macho64_link.fl) 对每个活动定义转换名字后加入 extdef_sym_indices。后续修复需区分运行时入口与用户内部符号，保留原本的调用目标，不能仅按名字合并地址。

加入 identity 函数后，两个 _main 地址为 0x100000290 和 0x1000002c0。[Darwin.duplicate_main](../../formal/Flurry/Neo/Recorded/Darwin/Proof.lean) 从三份真实 Mach-O 的 nlist_64 读出这两个地址。reject_ambiguous 对任意请求长度拒绝歧义，且仍可以按名字唯一读到 _identity。本次未修改生产链接器。

## 修复后复核

生产修复见 `fdfff341a`。用 `2d6ba776d` 的 Neo 源码重新构建采集器。最小反例 [only-main.fl](only-main.fl) 在 Darwin ARM64 真机通过签名检查并返回 42。真机 nm -m 只报告一个 external _main，地址为 0x100000290，用户 main 是 0x1000002b0 的 non-external 定义。

[旧镜像](../../formal/Flurry/Neo/Recorded/Darwin/Legacy.lean) 仍保留两个 external _main，独立接受歧义拒绝检查。[Darwin.Entry](../../formal/Flurry/Neo/Recorded/Darwin/Entry.lean) 覆盖修复后带叶函数的四份 Mach-O。它同时检查 LC_MAIN 选择外部入口、用户 main 的符号类型、两者地址不同，以及 BL 实际跳转至本地目标并写入返回地址。带叶函数时本地 main 位于 0x1000002c0。以上四份镜像在 Darwin ARM64 真机均验签成功并返回 42。

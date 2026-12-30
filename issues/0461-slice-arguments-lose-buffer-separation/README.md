# 0461 ALG-014 · 已声明的缓冲区分离无法传给切片参数

[复现](repro.fl) 的 `forward` 已要求
`separated(src.buffer(), dst.buffer())`。两个
[`Vec.as_slice`](../../library/std/collections/vec.fl) 分别借用
`&self.buffer()`。按[内存视图](../../docs/resource-management/memory-views.md)
的分离关系向下单调律，两个切片所指的范围应继续分离。
[对照](owners.fl) 保留相同的缓冲区分离前置条件，直接读取、写入向量元素。

从仓库根目录，用 Stage-0
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`
和基线 `05d9d21f` 的 sysroot 逐个运行

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 90 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- check issues/0461-slice-arguments-lose-buffer-separation/repro.fl --sysroot library --cache-dir tmp/alloc-cache
python3 -B development/luna_safe.py --max-jobs 1 --timeout 90 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- check issues/0461-slice-arguments-lose-buffer-separation/owners.fl --sysroot library --cache-dir tmp/alloc-cache
```

预期两者均退出 0。实际复现退出 1，在 `repro.fl:14` 报 E7307，
建议额外声明 `separated(src, dst)`。对照退出 0。向量描述符的分离与
所指缓冲区的分离应分别验证。修复应保留视图投影和既有分离证据，
未获分离证明的切片仍应按可能重叠处理。

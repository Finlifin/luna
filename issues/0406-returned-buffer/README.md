# 经枚举句柄重新取得的缓冲区指针被判失效

在 `a7b9922fa` 的 library 和 Stage‑0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457` 上复现。

```sh
src=issues/0406-returned-buffer/repro.fl
./target/release/luna check "$src" --sysroot library --no-cache -j 2
sed 's/append(wrap(v.ref))/append(Handle.wrap(v.ref))/' "$src" >/tmp/direct406.fl
./target/release/luna build /tmp/direct406.fl --sysroot library --no-cache -j 2 -o /tmp/direct406
/tmp/direct406
echo $?
```

`wrap` 同时声明描述符和入口缓冲区依赖。`append` 允许更新描述符并使旧缓冲区
失效，在 `push` 之后才获取返回的元素指针。依据
[存储世代](../../docs/resource-management/reachability.md)，此处取得的指针应指向当前
缓冲区。先前取得的指针仍应在相应旧世代被替换后失效。

原例检查退出 1，E7302 指向读取 `p`。仅将句柄改为直接构造，程序返回 42。

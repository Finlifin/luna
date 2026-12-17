# 0375 循环内 match 分支中的临时字符串导致运行时崩溃

在仓库根目录用 Stage-0 编译并运行独立程序。

```sh
./target/release/luna check issues/0375-loop-match-temporary/main.fl --sysroot library --cache-dir /tmp/luna-w4-driver -j 4
./target/release/luna build issues/0375-loop-match-temporary/main.fl --sysroot library --cache-dir /tmp/luna-w4-driver -j 4 -o /tmp/w4-loop-match
/tmp/w4-loop-match
```

期望程序对单个布尔值写入字符 1，通过断言并正常结束。实测检查、构建都返回 0，运行收到 SIGSEGV，退出码 139。

将两处分支中的临时字符串拼接分别改为 `std.fmt.format_into(out.ref, "{}", 1u32)` 和 `std.fmt.format_into(out.ref, "{}", 2u32)`，相同输入退出码为 0。去掉循环，仅对单个布尔值执行相同的 match 也能通过。

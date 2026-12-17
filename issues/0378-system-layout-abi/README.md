# 0378 系统调用约定误用于结构体布局

`library/std/net/sys_net.fl` 的 `ws2.WinPollFd` 结构体声明使用
`^attrs.abi(.system)`。该约定适用于函数，结构体布局只接受 `.c`。
Stage-0 的 `compiler/fcu_elab/src/sigs.rs` 对实际用到的结构体执行此检查。
在 Linux 主机上构建未使用这个 Windows 声明的程序时，可能不会触发检查。
自举编译器检查完整 sysroot 声明头时会在该结构体处报告 E5200。

在仓库根目录用独立的结构体和实际构造表达式验证两种属性。

```sh
d=$(mktemp -d)
src=issues/0378-system-layout-abi/main.fl
./target/release/luna check "$src" --sysroot library --cache-dir "$d/cache"
sed 's/abi(.system)/abi(.c)/' "$src" >"$d/control.fl"
./target/release/luna check "$d/control.fl" --sysroot library --cache-dir "$d/cache"
```

第一个命令退出 1，报告 E2001。对照程序退出 0。
修正位置仅为 `WinPollFd` 的布局属性，Winsock 函数仍应使用 `.system`。

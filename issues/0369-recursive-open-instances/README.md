# 0369 — 并行编译运行时依赖参数的互递归方法误报 E9001

在仓库根目录用同一版 Stage-0 release 运行

```sh
timeout 120 ./target/release/luna test issues/0369-recursive-open-instances/main.fl --sysroot library --cache-dir /tmp/luna-0369 --format concise
timeout 120 ./target/release/luna test issues/0369-recursive-open-instances/main.fl --sysroot library --cache-dir /tmp/luna-0369 -j 1 --format concise
```

三个入口使用同一运行时依赖类型的三个方法。它们构成运行时互递归，参数 `n` 严格递减至零，各方法的返回类型均已显式声明。应能正常编译并运行三个测试。

默认并行命令在本机三次退出 1，冷、热缓存均出现如下诊断，具体编号及方法随调度变化。

```text
error[E9001]: cyclic dependency detected: (open-instance 4077) -> (open-instance 4079) -> (open-instance 4078) -> (open-instance 4077)
  note: in `main.second`
```

同一缓存下 `-j 1` 命令退出 0，三个测试均通过。未修改编译器或缓存内容。

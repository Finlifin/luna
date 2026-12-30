# 0468 显式 comptime 形参下的 Vec 扩容效应出现未替换的环境洞

状态为待处理。请核对运行时依赖 allocator 在调用点的效应替换。
基线 `8558ade5` 的 Web 消费端直接出现这个错误。下面的 Bash 命令在
`a6aedc74` 上仅覆盖回旧版 JSON 源文件，同样复现。Linux x86-64，
Stage-0 与 [Web 复现](../0471-cached-web-tests-crash-in-async-slot-initialization/README.md) 相同。

```bash
S0=/home/fin/luna/target/cargo/release/luna
scratch=$(mktemp -d)
overlays=()
for file in lib codec dom writer; do
  rel="packages/json_kit_neo/src/$file.fl"
  git show "8558ade5:$rel" >"$scratch/$file.fl"
  overlays+=(--overlay "$PWD/$rel=$scratch/$file.fl")
done
python3 -B development/luna_safe.py --quiet-summary --max-jobs 1 --timeout 110 \
  --luna-bin "$S0" -- test packages/web_kit --sysroot library --no-cache "${overlays[@]}"
```

实际退出 1。首条 E7301 在 `packages/json_kit_neo/src/writer.fl:180` 的
`out.try_reserve(32usize)`。声明包含 `out.grow_effect(alloc) and read(v)`，
诊断要求添加 `kill(env_hole_0.interior)`。这里的 `alloc` 是输出向量的运行时依赖。

预期依照实际分配器身份核对扩容效应。如果确有遗漏，诊断应指出源码可表达的资源。
请对照显式 `comptime T: Type` 与从 `v: *T` 推断类型两种签名。
`cc26101c` 已让库端推断类型，并改为一次追加校验后的数字切片。
这恢复了 Web 消费端的编译，编译器侧根因仍待确认。

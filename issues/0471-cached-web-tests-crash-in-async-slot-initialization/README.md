# 0471 复用原生测试缓存时，Web 回环测试在异步槽初始化处崩溃

2026-12-27 在 `b40b5205` 归档上用包含 `72af6219` 的 Stage-0 发布版
（SHA-256 前缀 `211592204570`）已无法复现。按下述方法在显式空缓存和默认缓存
各连续执行五轮，另执行一次 `--no-cache`。每轮均退出 0，五项断言组全部通过。
两种缓存下的首次依赖均为 `libflurry_deps_ada45bafc399a29b.so`，
第二至五次均为 `libflurry_deps_7c214cc6ddebcd6a.so`。
冷、热共享库名仍有差异。Web 包源码没有改变，编译器和 sysroot 均有更新，
本次没有二分定位消除崩溃的提交。

## 原始复现

复现版本 `4bf342dd`，Linux x86-64，Stage-0 SHA-256 为
`4d41add51fb2d3f1227d050370ab1ed8f9820a8753ac1b10f1623d4d8c8a57d6`。

在仓库根目录运行以下 Bash 命令。需要能运行 io_uring 和回环 TCP。

```bash
S0=/home/fin/luna/target/cargo/release/luna
cache=$(mktemp -d)
for i in 1 2; do
  python3 -B development/luna_safe.py --quiet-summary --max-jobs 1 --timeout 110 \
    --luna-bin "$S0" -- test packages/web_kit --sysroot library --cache-dir "$cache"
  echo "run $i exit $?"
  readelf -d packages/web_kit/target/luna/tests/pkg14_tests_s0 | grep flurry_deps
done
python3 -B development/luna_safe.py --quiet-summary --max-jobs 1 --timeout 110 \
  --luna-bin "$S0" -- test packages/web_kit --sysroot library --no-cache
```

预期三次均退出 0，保留真实 Keep-Alive、流水线请求、JSON、SSE 和任务回收断言。

- 首次退出 0，5 项通过，依赖 `libflurry_deps_0a760dfe90658e11.so`。
- 原样复用同一目录后退出 1，4 项通过，
  `bench2_http_json_keepalive_pipelining_and_sse_gateway_e2e` 被信号终止。
  本机 coredump 记录 SIGSEGV，栈顶是
  `builtin.mem.raw.raw_write<AsyncSlot<bool>>`，位于
  `libflurry_deps_f784013bfe1bba6e.so + 0x4e789`。
- 禁用缓存退出 0，5 项通过。默认缓存也复现失败。

[回环用例](../../packages/web_kit/src/tests.fl) 和
[异步槽初始化](../../library/builtin/runtime/continuation.fl#L461) 可用于定位。
共享库文件名是本机观察值。尚未确定偏差来自缓存内容、链接还是其他生成阶段。
验收应覆盖同目录连续构建以及默认缓存，不能只验首次构建。

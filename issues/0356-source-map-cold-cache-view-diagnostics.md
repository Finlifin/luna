# 0356 Stage-0 对 SourceMap 视图的 E7302 取决于缓存状态

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `8df016d2`

在 dev 4e6436d5d，target/release/luna 0.1.0，从仓库根目录执行。
以下复现与 compiler-neo 的词法实现无关。

```sh
cache=$(mktemp -d)
./target/release/luna test packages/source_map --sysroot library --cache-dir "$cache"
./target/release/luna test packages/source_map --sysroot library --cache-dir "$cache"
```

首次退出 1，指向 packages/source_map/src/tests.fl 中
source_views_survive_directory_growth 的 246、249、250 行。
第二次未改源码，退出 0，13 项通过。另一个最小消费者也能复现该依赖的诊断，
将以下文件放在仓库 tmp/probe 下并对该包重复上面的测试。

```flurry
-- package.fl
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "probe",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        std: { namespace: "lang.flurry" },
        source_map: { path: "../../packages/source_map" },
    },
}
```

```flurry
-- src/lib.fl
use source_map.SourceMap;

test empty_map {
    var map = SourceMap<>.new();
    std.panic.assert(map.is_empty());
}
```

[增量查询的失败规则](../docs/compilation/incremental-queries.md#失败与循环)要求
失败不能成为后续生成的成功凭据。相同输入的诊断和接受边界应一致。
SourceMap.buffer() 描述快照内部存储，add 的 outcomes 单列目录和名称表的失效。
需比较从源码取得及从 .flimg 恢复的视图、效果和验证结果，根因尚未确定。

影响 compiler-neo 的独立冷启动 check 和 test。-j 1 与 -j 2 均能复现。
另取空目录先成功 build compiler-neo/umbrala 后再 test compiler-neo --workspace，
O0、O2 均通过，过程中没有复用失败运行的产物。

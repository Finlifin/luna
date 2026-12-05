# 时间

`std.time` 提供以下核心时间类型与操作：

- `Duration`：含 `ZERO`、`NANOS_PER_SEC`/`MILLIS_PER_SEC` 等常量、纳秒归一化构造、`checked_*`/`saturating_*` 运算及 `Copy`/`Clone`/`Eq`/`Ord`/`Hash`/`Debug`/`Splice` 实现。
- `TimeErr`：`Overflow`、`NonMonotonic(Duration)`、`InvalidFloatDuration`、`ClockUnavailable(i64)`，实现 `Copy`/`Clone`/`Eq`/`Debug`/`Display`/`Send`/`Sync`。
- `Instant`：单调时钟时间戳（`now`、`checked_duration_since`、`saturating_duration_since`、`duration_since`、`elapsed`、`checked_add`、`checked_sub` 及 `Copy`/`Clone`/`Eq`/`Ord`/`Hash`/`Debug`/`Send`/`Sync`）；时钟观察 `now`/`elapsed` 不标记为 `pure`。
- `SystemTime`：以 `UNIX_EPOCH` 为基准的墙上时钟时间戳（`UNIX_EPOCH`、`now`、`duration_since`、`elapsed`、`checked_add`、`checked_sub` 及 `Copy`/`Clone`/`Eq`/`Ord`/`Hash`/`Debug`/`Splice`/`Send`/`Sync`）；NTP 回拨通过 `TimeErr.NonMonotonic` 报告。
- `sleep(dur: Duration)`：同步挂起当前 OS 线程。

`Instant.now()`、`SystemTime.now()` 与 `sleep` 在宿主 OS 时钟原语（`CLOCK_MONOTONIC`/`CLOCK_REALTIME`/`nanosleep`）接入前使用 `HOOK(@llvm-effects)` 进程级单调原子计数回退。

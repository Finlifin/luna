# `datetime` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining calendar-system conversions, timezone offset resolution, timestamp formatting/parsing contracts, pure civil value descriptors, compile-time duals, and injectable clock/timezone algebraic effects.

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `meta`, `std` (`std.time.SystemTime`).
- **Strict Separation from Tier 1 `std.time`**:
  - Tier 1 `std.time` provides only monotonic `Instant`, nanosecond `Duration`, raw `SystemTime` timestamps, and `sleep`.
  - Calendar systems, timezone databases, and text formatting/parsing live strictly outside Tier 1 (protocols in Tier 2 `datetime`, engines/data in Tier 3).
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No Gregorian, ISO-8601, Julian, Islamic, or lunar calendar conversion engines.
  - No IANA `tzdata` database, `/usr/share/zoneinfo` loaders, or DST transition tables.
  - No RFC3339, RFC2822, ISO-8601, or strftime parser/formatter state machines.
  - No direct OS wall-clock or `TZ` environment reads.

## Exported API

| Item | Kind | Description |
|---|---|---|
| `DateTimeErr` | `enum` | `InvalidDate`, `InvalidTime`, `AmbiguousLocalTime`, `NonExistentLocalTime`, `UnknownTimeZone`, `ParseFailed`, `FormatFailed`, `Overflow` |
| `Weekday` | `enum` | `monday`..`sunday` (`snake_case` variants, `day_number_from_monday`, `is_weekend`) |
| `CivilDate` | `struct` | Pure civil date value descriptor (`year`, `month`, `day`) |
| `CivilTime` | `struct` | Pure civil time descriptor (`hour`, `minute`, `second`, `nanosecond`, `MIDNIGHT`) |
| `UtcOffset` | `struct` | Signed offset in whole seconds (`UTC`, `from_whole_seconds`, `total_seconds`, `is_utc`) |
| `Calendar<system: Symbol>` | `trait` | Calendar conversions (`to_epoch_days`, `from_epoch_days`, `days_in_month`, `is_leap_year`, `weekday_of`) |
| `TimeZone` | `trait` | Zone name, UTC-to-offset lookup, and local-to-UTC resolution |
| `DateTimeFormat<fmt: Symbol>` | `trait` | Zero-allocation `ByteWriter` formatting (`format_timestamp`) and `parse_timestamp` |
| `ComptimeCalendar<system: Symbol>` | `pure comptime trait` | Compile-time dual of `Calendar` with identical method names and value-reference `self` |
| `ComptimeDateTimeFormat<fmt: Symbol>` | `pure comptime trait` | Compile-time dual for static `parse_timestamp` |
| `system_clock` | `effect` | `pub effect system_clock() -> SystemTime;` |
| `local_timezone` | `effect` | `pub effect local_timezone() -> str;` |

## Tier 3 Usage & Handler Sketch

```flurry
use builtin.fmt.ByteWriter;
use builtin.{i128, str}
use datetime.{DateTimeErr, DateTimeFormat, TimeZone, local_timezone, system_clock}
use std.time.SystemTime;

fn write_current_rfc3339(
    tz: *Z,
    formatter: *F,
    out: *W,
) -> #[system_clock, local_timezone] ![DateTimeErr, W.as(ByteWriter).Err] void
where
    Z :- TimeZone,
    F :- DateTimeFormat<.rfc3339>,
    W :- ByteWriter,
{
    let now: SystemTime = system_clock()#;
    let _zone_hint: str = local_timezone()#;
    let dur = now.duration_since(SystemTime.UNIX_EPOCH)! {
        _ => return error DateTimeErr.Overflow,
    };
    let utc_nanos: i128 = i128.as(TryFrom<u128>).try_from(dur.as_nanos())! {
        _ => return error DateTimeErr.Overflow,
    };
    let offset = tz.offset_at_utc(utc_nanos)!;
    formatter.format_timestamp(utc_nanos, offset, out)
}
```

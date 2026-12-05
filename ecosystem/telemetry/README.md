# `telemetry` (`lang.flurry.telemetry`)

Official Tier 2 thin protocol package for non-invasive algebraic-effect structured logging, distributed tracing, and metrics in Flurry.

## Package Boundary

`telemetry` decouples application instrumentation from collection and export backends using thin `effect enum` groups (`Log`, `Trace`, `Metric`) and zero-allocation field visitors (`LogFieldSink`, `LogValue`, `StructuredField`). It depends only on Tier 1 `builtin` and `meta`—zero heap allocations and no `std` dependency are required by the protocol itself.

- **Organization namespace**: `lang.flurry`
- **Tier**: `.tier2_protocol`
- **Tier 1 dependencies**: `builtin`, `meta`
- **Tier 2 dependencies**: none
- **No implicit prelude**: imported explicitly via `use telemetry.{...}`

### Explicitly Excluded (Tier 3 Only)

Per Tier 2 thin-protocol rules (`WL-10` §1.3 & §3.2), this package contains **zero** concrete exporters or sinks:

- No OTLP/gRPC/HTTP trace or metric exporters
- No Prometheus exposition scrapers or OpenTelemetry SDK pipelines
- No console, ANSI, or JSON log formatters or file rotators
- No ring-buffer batching queues or probabilistic samplers
- No `^attrs.effects.direct_passing` on parameterized operations (`direct_passing` applies only to zero-argument synchronous effects)
- No `__flurry_*` keys inside `telemetry.attrs` (uses plain domain-prefixed keys `telemetry_redact`, `telemetry_field_name`)

## Exported API

- **Errors** (`src/errors.fl`): `TelemetryErr` (`SinkUnavailable`, `BufferFull`, `InvalidSpan`, `ExportFailed`)
- **Types** (`src/types.fl`): `Severity` (`trace`, `debug`, `info`, `warn`, `err`, `fatal`), `SpanId`, `FieldScalar`, `LogField`
- **Traits** (`src/traits.fl`): `LogFieldSink`, `LogValue`, `StructuredField`, `ComptimeLogScalar` (`pure comptime trait` using `self` value-reference semantics)
- **Algebraic Effects** (`src/effects.fl`): `effect enum Log`, `effect enum Trace`, `effect enum Metric`
- **Domain Attributes** (`telemetry.attrs`, implemented in `src/attrs_impl.fl`): `redact`, `field_name(name: str)`

## Tier 3 Usage & Handler Sketch

```flurry
use builtin.{Slice, str, u64}
use std.fmt.println;
use telemetry.{Log, LogField, Severity, SpanId, StructuredField, Trace}

pub struct RequestMeta {
    request_id: u64,
    ^telemetry.attrs.redact
    auth_token: str,
}

fn handle_request(meta_info: *RequestMeta) -> #[Log, Trace] u64 {
    let empty_fields: Slice<LogField> = Slice<LogField>.empty();
    let span = Trace.enter_span("http.handle", "api", empty_fields)#;
    Log.event(Severity.info, "api", "processing request", empty_fields)#;
    Trace.exit_span(span)#;
    meta_info.request_id.*
}

fn run_with_console_telemetry(meta_info: *RequestMeta) -> u64 {
    handle_request(meta_info)# {
        Log.event(_level, target, message, _fields) => println("[{}] {}", target, message)! {
            catch _ => {},
        },
        Log.enabled(_level, _target) => true,
        Trace.enter_span(_name, _target, _fields) => SpanId.new(1u64),
        Trace.exit_span(_id) => {},
        Trace.record_field(_id, _field) => {},
    }
}
```

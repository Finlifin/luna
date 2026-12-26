# observability

Use the ordinary telemetry effects for named fields. Their slices borrow
the argument values for the duration of the handler call. The field count
comes from the call site and text retains its full length.

```flurry
use observability as log;

log.info { "login", user: "alice", retries: 2u32, ok: true }#;
log.increment { "requests", method: "GET" }#;
let id = log.enter { "query", table: "users" }#;
log.close_telemetry_span(id)#;
```

Use `event` for an explicit severity and target, `gauge` to set a value,
and `observe` to sample a histogram. Implement `AsField` for domain values.
The separate Wire effects keep the bounded inline format for ring storage.

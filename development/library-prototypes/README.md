# Historical library prototypes

> **Archive Notice**: This directory preserves early pre-FCU library drafts outside the compiled sysroot. Current built-in packages live directly in `library/` (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`), where native `?T` (`OptionalOps`/`OptionalUnwrap`) and `!E T` live in `library/builtin/types/` and runtime-dependent allocator containers live in `library/std/`. Flurry does **not** define `Option` or `Result` enums.

These files are not executable APIs, tests, or language specifications.

| Draft | Historical note |
| --- | --- |
| builtin/option_unwrap.fl, builtin/result_unwrap.fl | Historical panic/control-transfer drafts for native `?T` / `!E T` operations (superseded by `library/builtin/types/optional_ops.fl` and error-result operations in `library/builtin/`). |

The public `println` uses a comptime format string. At each call,
`std.fmt.Parse(format)` supplies the variadic domain and every field must
implement `Display` (see historical record [archive/std-host-foundation.md](../archive/std-host-foundation.md)).

Historical library delivery and text-view provenance design notes are preserved in
[archive/libraries-and-delivery.md](../archive/libraries-and-delivery.md) and
[archive/solvers-resources-and-lowering.md](../archive/solvers-resources-and-lowering.md).
Do not reintroduce placeholder bodies or aliases merely to make names resolve.

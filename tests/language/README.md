# Standalone Flurry language tests

Run the standalone tests and template instances against the repository sysroot:

```sh
./target/release/luna test tests/language/main.fl --sysroot library
```

Add `--filter generic` to run the two generic-call tests only.
Use `--filter conditional_move_` to check per-owner destruction across loops,
repeated operation requests and closure calls.
The suite covers generic calls, tuples and records, enum payloads, alternatives,
negation and guards, let-else, closures, defaults, trait dispatch, comptime
branch selection, quote calls, short-circuiting, pointer writes, loops, extended
arguments and observable destruction. Template instances cover imported setup,
explicit value and Type inputs, old-value postconditions, and destruction on
normal and early exits. Shared templates live in `fixtures.fl`.

This suite is a small source-level integration set, not complete language
coverage. Compiler crates and `compiler-neo/tests/stage0_suite/` retain more
extensive behavior and rejection coverage. See [the test runner interface](../../development/source-tests.md).

# Copper TUI

The `copper_tui` package brings together declarative
[widgets](../copper_ui), [reactive state and controllers](../copper_runtime),
[terminal input](../copper_input), [cell rendering](../copper_surface)
and the [Linux x86-64 terminal host](../copper_host).

## Try the counter

Set `STAGE1` to the stage-1 executable and run these commands from the
repository root. TPDE builds the counter without libc or a dynamic loader.

```sh
mkdir -p target/copper
"$STAGE1" build packages/copper_tui/examples/counter --sysroot library \
    -Z backend=tpde -O 0 -o target/copper/counter
target/copper/counter --keys '++++-'
target/copper/counter
```

Press `+` or `-`, use the arrow keys, or click to count. Each change
highlights the value for 200 ms. Press `r` to reset and `q` or Escape to quit.

## Application lifecycle

Implement [`Application`](src/application.fl) on the model and pass
`model.ref` to `run`. The [counter](examples/counter/src/main.fl)
shows how to combine `State`, a deadline, and a `panel` in one model.

1. `input` receives each decoded event in order. A pooled coroutine tracks
   the pointer from press to release. Read its `Gesture` during the callback.
2. `update` receives one combined dirty mask per update. Bit 0 marks
   initial display, input, resize, or an explicit `frame.refresh()`. Use bits
   1 through 63 for changes and deadlines. `frame.now` counts milliseconds
   from session start. Set `frame.finished` to end the session.
3. `paint` gets a cleared screen. Draw directly or use `Mount.present`.
   The loop compares the two most recent screens and sends only changed
   runs to the terminal. A resize requests a full redraw.

By default the loop groups events from one read into one update. When idle it sleeps
until input, a signal, or the next clock or decoder deadline. A pending
Escape expires on an empty poll after 32 ms. Bytes already waiting after
a slow paint get decoded first. The live host rejects screens
larger than 1,048,576 cells with `TermErr.Unsupported` and restores terminal
settings on return, including error returns.

Use `run(model.ref, .initial = "++")` to inject startup keys after mounting
at the actual terminal size. These keys go through the live controller
before the first read. The two screen pages share one reusable ANSI output
buffer. Identical frames produce no terminal write.

## Replay and testing

`replay(model.ref, notation, cols, rows)` parses key notation such as
`"a<Escape>"`. `replay_events` accepts a slice of decoded events including
mouse input. Both paint an initial frame, advance virtual time by one
millisecond per event and return the last painted screen. They skip events
after the application finishes and leave future deadlines pending. Supply
bounded dimensions suitable for an in-memory screen.

Pass `.batched = true` to `run`, `replay`, or `replay_events` for long
input bursts. Input and update still run in order for each key. Consecutive
text, arrows, Backspace and Delete share a paint. Pointer events, focus
changes, page navigation, and shortcuts with Ctrl, Alt or Super keep
separate paints so hit testing sees the latest layout. Live batches stop
at each terminal read. Use the default replay mode if an application needs
paint side effects between ordinary keystrokes.

Run unit tests and the optional Python 3.11+ pseudo-terminal check against
the example binary built above.

```sh
"$STAGE1" test packages/copper_tui --sysroot library -Z backend=tpde
python3 -B packages/copper_tui/tests/test_counter.py target/copper/counter
```

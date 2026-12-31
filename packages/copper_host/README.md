# copper_host

Copper's Linux x86-64 terminal transport uses Flurry's Linux syscall bindings.
There is no terminal library, helper process or libc API in the transport.
The final executable's link dependencies depend on the compiler backend.

`Terminal.open()` acquires exclusive use of the process's terminal, saves
stdin's kernel termios, enters raw mode and switches stdout to the alternate
screen. Both descriptors must be terminals. Copper requests SGR mouse button
and drag events, focus events and bracketed paste. The application draws its
own cursor. A second open reports `TermErr.InUse`.

- `size()` returns (columns, rows), with an 80 × 24 fallback for unknown size.
- `read(timeout_ms, out)` appends up to 4096 bytes to a reusable byte vector.
  Zero polls once and negative waits indefinitely. A timeout, interruption
  or resize can return true with no new bytes. Refresh geometry on each wake.
  A hangup or termination request returns false. Errors carry the kernel
  result where applicable. A custom allocator's allocation failure happens
  before reading, leaving the terminal bytes available for a retry.
- `write(text)` and standalone `output(text)` write all bytes to stdout.
  Use `output` for redirected output. Both APIs pass through terminal escapes,
  so paint untrusted input with the cell renderer before writing a frame.

Keep the session on one thread. Open it before starting worker threads and
join them before dropping it. Linux signal masks are per-thread. Copper polls
a close-on-exec signalfd alongside stdin for WINCH, HUP, INT, QUIT and TERM.
It leaves signals already blocked by the caller to that caller. Spawned
children inherit the signal mask and should reset it before exec. Raw Ctrl+C
is an input byte. External SIGINT requests shutdown on the next read.

On normal or error return, the guard restores termios, resets presentation
modes, closes the signal port and restores the prior signal mask. Cleanup is
best effort on disconnected devices. Aborting the process or sending SIGKILL
prevents destructors from running.

## Native checks

From the repository root with `S1` set to the Stage-1 executable:

```sh
"$S1" test packages/copper_host --sysroot library
"$S1" build packages/copper_host/tests/probe --sysroot library -Z backend=tpde -o target/copper-host-probe
python3 -B packages/copper_host/tests/test_pty.py target/copper-host-probe
readelf -d target/copper-host-probe
```

The integration test creates a fresh PTY per case and checks non-terminal
rejection, nested open, raw input, timeout, resize, normal and error returns,
signal delivery, mode restoration and signal-mask restoration.

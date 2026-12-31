# Copper input

A bounded terminal byte decoder and Lava key-notation reader. Both deliver
`Event` through the same `on_input` effect. The package uses only Flurry
`std` and the implicit builtins. It does not read a file descriptor,
select a terminal mode, or run a timer.

```flurry
use copper_input.{Decoder, Event, Key, on_input, replay}
use std.prelude.*;

fn count_returns(input: str) -> usize {
    var count = 0usize;
    replay(input)# {
        on_input(e) => {
            if e.key == Key.enter { count += 1usize; }
        },
    }
    count
}
```

## Event loop

Create one `Decoder.new()` per input stream. Pass each slice exactly once
to `stream(bytes)#`. Call `timeout()#` after an inter-byte timeout when
`pending_escape()` is true, and `eof()#` at end of input. Handle
`on_input(e)` in all three calls. This path streams scalars directly and
requires no event buffer. For a reusable `Vec<Event>`, the equivalent
adapters are `feed(bytes, out)`, `flush_escape(out)`, and `finish(out)`.
These append and may grow the vector, invalidating borrowed views into it.

- Text carries one Unicode scalar. `is_char(ch)`, `control(ch)` and
  `meta_key(ch)` filter out pasted input. Bracketed paste delivers
  `paste_start`, literal text with `pasted` set (including controls), and
  `paste_end`. On EOF an unfinished marker is replayed as text and the
  paste is closed. Invalid UTF-8 becomes U+FFFD.
- SGR mouse events use zero-based cell coordinates. Left, middle and right
  buttons are 1, 2 and 3. A drag with no button uses 0. `Key.function`
  stores the function number in the same `button` field.
- Recognizes CSI and SS3 navigation, function keys, focus reports, xterm
  modifyOtherKeys and Kitty CSI-u text/modifier reports. Repeats produce
  presses. Releases and associated text fields are ignored. Unsupported
  sequences and oversize parameters are discarded at the final byte.
- A lone ESC is held until timeout to distinguish Escape from Alt and
  control sequences. Conventional byte input aliases Tab with Ctrl-I
  and Enter with Ctrl-M / Ctrl-J. DEL is Backspace and BS is Ctrl-H.
  Explicit CSI-u modifier reports can distinguish those chords.

## Notation

`keys("iHello world<Escape>:w file.txt<Return>")` preserves literal spaces
for replay. `chords("<Space> f f")` skips ASCII spaces between strokes
for keymap bindings, as does `replay(input, .separated_keys = true)#`.
Use `<lt>`, `<gt>`, `<SPC>`, `<CR>`, `<BS>`, `<F12>`, `<C-x>`,
`<M-x>`, `<C-S-Left>` or `<D-x>`. Unknown bracketed text stays literal.

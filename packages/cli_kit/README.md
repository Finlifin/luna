# cli_kit

```flurry
use cli_kit.Command;
use std.prelude.*;

struct Build {
    ^cli.attrs.short('j')
    pub jobs: u16 = 4u16,
    pub verbose: bool,
    pub output: ?String,
    ^cli.attrs.positional(0usize)
    pub files: Vec<String>,
}

let options = Command<Build>.parse_line("-j8 --verbose a.fl b.fl")!;
```

Declare a dependency on the cli protocol package for its field attributes.
Public field names supply the default long option. Booleans are switches,
optional fields may be absent, Vec fields collect repeated values, and other
fields are required unless a constant default is provided. Values use
ArgValue<.gnu> or FromStr. Use String for owned text.

Use `Command<Build>.parse(argv.ref)` with an ArgvList excluding the program
name. Generate a CommandSpec for help with `Command<Build>.schema(.name = "build")`.
Dynamic and nested commands can keep using CommandSpec and ParsedMatches.
Use `matches.value("key", .index = i)` to borrow a value and
`matches.boolean("key")` to distinguish missing, false and invalid text.

## Argument boundaries

Use `CommandSpec.new("tool", .strict = true)` to reject undeclared
positionals and words before a child selector. Configure each node with
`.forward_tail = true` to capture all words after an unconsumed `--`,
or `.negative_numbers = true` to treat a dash followed by a digit as a word.
Read the tail with `forwarded_len()` and `forwarded(i)`.

For an option with three separate operands, `.join = "::"` consumes three
words and inserts a colon at each boundary. Each ASCII separator consumes
one more operand. Attached values, including `--option=value`, are already
complete. Use `.allow_empty = false` for nonempty inputs. Register an exact
shortcut with `cmd.shortcut(node, "-g0", "debug", "none")`.

Use `count_all(key)`, `value_at(key, i)` and `spelling(key, i)` for explicit
values across selected levels in argument order. A long option retains its
name, a short option retains its own suffix (e.g. `-Ldir` in `-gLdir`),
and positionals have empty spellings. Ordinary `value` and `count` look
up the innermost binding.

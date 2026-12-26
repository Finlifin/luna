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

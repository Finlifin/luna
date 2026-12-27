# `cli` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining style-parameterized command-line argument deserialization (`FromArgs<style: Symbol>`), single-value parsing (`ArgValue<style: Symbol>`), argument descriptors (`ArgDescriptor`), `CliErr`, and plain domain-prefixed metadata attributes (`cli.attrs`).

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `meta`, `std` (`std.mem.{AllocErr, Allocator, DefaultAllocator}`).
- **Allocator & Attribute Conventions**:
  - `FromArgs.from_args` and `ArgValue.parse_arg_value` use Flurry's runtime-dependent allocator clause (`where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default`) and never hardcode `SystemAllocator`.
  - All `cli.attrs.*` constructors emit plain `cli_*` top-level `meta.Object` keys and never use compiler-reserved `__flurry_*` keys, allowing multiple field attributes (`^cli.attrs.short('v')`, `^cli.attrs.long("verbose")`, `^cli.attrs.help("...")`) to merge cleanly without overwriting one another.
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No POSIX/GNU/getopt flag lexers or argument-parsing state machines.
  - No subcommand dispatch engines, ANSI help text formatters, or shell completion generators.
  - No direct process-global `std.env.args` or `std.env.var` coupling.
  - No global `^attrs.derivation.default` strategy for open `Symbol` tags (Tier 3 derivers export named strategies selected via `.use(...)`).

## Exported API

| Item | Kind | Description |
|---|---|---|
| `CliErr` | `enum` | `MissingArgument`, `UnknownFlag`, `InvalidValue`, `DuplicateFlag`, `MissingSubcommand`, `HelpRequested`, `VersionRequested`, `AllocFailed` |
| `ArgDescriptor` | `struct` | Pure descriptor (`long_name`, `short_name`, `positional_index`, `takes_value`, `required`, `help_text`, `is_positional`, `is_flag`) |
| `FromArgs<style: Symbol>` | `trait` | CLI parser contract (`arg_descriptors`, allocator-parameterized `from_args`) |
| `ArgValue<style: Symbol>` | `trait` | Single argument value decoder (`parse_arg_value`) |
| `attrs.short(flag: char)` | `pure comptime fn` | `{ cli_short: flag }` |
| `attrs.long(flag: str)` | `pure comptime fn` | `{ cli_long: flag }` |
| `attrs.positional(index: usize)` | `pure comptime fn` | `{ cli_positional: index }` |
| `attrs.env_fallback(var_name: str)` | `pure comptime fn` | `{ cli_env_fallback: var_name }` |
| `attrs.help(text: str)` | `pure comptime fn` | `{ cli_help: text }` |
| `attrs.value_name(label: str)` | `pure comptime fn` | `{ cli_value_name: label }` |
| `attrs.shared` | `const Object` | `{ cli_shared: true }` |
| `attrs.forward` | `const Object` | `{ cli_forward: true }` |
| `attrs.subcommand` | `const Object` | `{ cli_subcommand: true }` |
| `attrs.required` | `const Object` | `{ cli_required: true }` |

## Tier 3 Derivation & Usage Sketch

```flurry
use builtin.{Slice, Type, bool, str}
use cli.{CliErr, FromArgs}
use std.mem.{AllocErr, Allocator, DefaultAllocator}
use std.string.String;

pub struct AppOptions
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    ^cli.attrs.short('v')
    ^cli.attrs.long("verbose")
    ^cli.attrs.help("Enable verbose diagnostic output")
    verbose: bool,

    ^cli.attrs.long("endpoint")
    ^cli.attrs.env_fallback("APP_ENDPOINT")
    endpoint: String<.A = A, .allocator = allocator>,
}

derive FromArgs<.gnu>.use(cli_lib.derive_parser) for AppOptions<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;

fn parse_app_options(args: Slice<str>) -> ![CliErr, AllocErr] AppOptions<.A = A, .allocator = allocator>
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    AppOptions<.A = A, .allocator = allocator>
        .as(FromArgs<.gnu>)
        .from_args<.A = A, .allocator = allocator>(args)
}
```

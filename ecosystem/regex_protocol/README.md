# `regex_protocol` (`lang.flurry.regex_protocol`)

Official **Tier 2 thin protocol package** for compile-time and runtime regular expression matching in Flurry.

## Package Boundary

Regular expressions are explicitly excluded from all six Tier 1 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`). Tier 1 provides only general-purpose building blocks (`builtin.ConcatPatternView`, `meta.patterns.TuplePatternView`, `meta.code` CMTT contextual code, and `builtin.iterator.emit_item`).

`regex_protocol` bridges Tier 1 pattern/CMTT primitives with Tier 3 regex engines.

### Explicitly Excluded (Tier 3 Responsibility)

- DFA, NFA, PikeVM, or backtracking state-machine engines (`regex_dfa`, `pike_nfa`, etc.)
- Regular expression syntax parsers, ASTs, or NFA/DFA compilers
- Unicode character class tables (`\p{...}` — consume `unicode_protocol` + Tier 3 UCD data instead)
- Default derivation strategies (`^attrs.derivation.default`) for open `Symbol` flavors
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `RegexErr`
- **Value Descriptors**: `RegexSpan`, `RegexFlags`, `MatchAnchor`, `CaptureGroupInfo`
- **Runtime Traits**: `RegexMatchOps`, `RegexCapturesOps`, `RegexReplace`, `DynamicRegexCompile<flavor: Symbol>`
- **Compile-Time / CMTT Protocol**: `PatternMatchCode<T>`, `PatternCompile<flavor: Symbol>` (producing `!RegexErr PatternMatchCode<CaptureLayout(pattern)>`), `ComptimeRegexMatchOps`
- **Domain Attributes** (`regex_protocol.attrs`, plain non-`__flurry_*` keys): `flavor`, `flags`, `anchored`

## Tier 3 Usage Sketch

```flurry
use builtin.{str}
use regex_protocol.{PatternCompile, RegexMatchOps, RegexSpan}
use regex_dfa.RegexMatcher;

fn extract_ssh_protocol(uri: str) -> ?str {
    -- Tier 1 ConcatPatternView strips fixed prefixes; Tier 3 RegexMatcher implements
    -- regex_protocol.PatternCompile<.dfa_linear> and meta.patterns.TuplePatternView.
    uri match {
        "ssh://" ++ _ => {
            let matcher = RegexMatcher { input: uri }
            matcher match {
                ("(ssh)://([^@/?#]+)@([^:/?#]+)", protocol, user, host) => protocol,
                _ => null,
            }
        },
        _ => null,
    }
}
```

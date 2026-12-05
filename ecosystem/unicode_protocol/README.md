# `unicode_protocol` (`lang.flurry.unicode_protocol`)

Official **Tier 2 thin protocol package** for high-level Unicode text algorithms: UAX #29 segmentation, UAX #15 normalization, UTS #10 collation (UCA), locale-aware casing, and UCD property queries.

## Package Boundary

Per `04-builtin-types-math-iterators-fmt.md` §3.5.3, Tier 1 `builtin.text` (`str`) and `std.string` (`String`) cover **only** RFC 3629 UTF-8 validation, scalar (`char`) iteration, ASCII helpers, and basic byte/prefix scanning. Complex, data-table-driven Unicode algorithms are strictly excluded from Tier 1 and abstracted here so Tier 3 libraries (such as `icu4x_flurry`, `unicode_seg`, `uca_collator`) interoperate cleanly.

### Explicitly Excluded (Tier 3 Responsibility)

- UCD, CLDR, or DUCET compressed trie lookup tables (GraphemeBreakProperty, Canonical_Combining_Class, SpecialCasing, EastAsianWidth, collation weights)
- Concrete UAX #29 / UAX #15 / UTS #10 / UAX #9 / UAX #14 algorithmic engines
- Legacy non-UTF-8 character encodings (Shift-JIS, GB18030, UTF-16, Latin-1 — handled by Tier 2 `encoding`)
- UTF-8 validation primitives (handled by Tier 1 `builtin.text` / `std.string`)
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `UnicodeErr`
- **Value Descriptors**: `TextSegment`, `BoundaryKind`, `NormalizationForm`, `QuickCheckAnswer`, `CollationStrength`, `CaseFirst`, `CollationOptions`, `CaseMappingKind`, `LocaleTag`, `GeneralCategory`, `EastAsianWidth`
- **Runtime Traits**: `Segmenter<boundary: Symbol>`, `Normalizer<form: Symbol>`, `Collator<tailoring: Symbol>`, `CaseMapper<locale: Symbol>`, `UnicodeProperties<version: Symbol>`
- **Compile-Time Duals**: `ComptimeSegmenter`, `ComptimeNormalizer`, `ComptimeCollator`, `ComptimeCaseMapper`, `ComptimeUnicodeProperties`
- **Domain Attributes** (`unicode_protocol.attrs`, plain non-`__flurry_*` keys): `locale`, `normalization`, `tailoring`

## Tier 3 Usage Sketch

```flurry
use builtin.{str}
use builtin.fmt.ByteWriter;
use unicode_protocol.{Normalizer, UnicodeErr}

fn write_nfc(normalizer: *N, input: str, out: *W) -> ![UnicodeErr, W.as(ByteWriter).Err] void
where
    N :- Normalizer<.nfc>,
    W :- ByteWriter,
{
    normalizer.normalize_into(input, out)
}
```

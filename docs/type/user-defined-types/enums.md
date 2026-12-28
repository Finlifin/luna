# `enum`

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/user-defined-types/enums.md)

## Introduction

An `enum` defines a closed nominal set of variants. Every inhabited value belongs to exactly one leaf variant, which may carry no payload (unit variant), positional payloads (tuple variant), or named fields (struct variant).

In Flurry, variant discrimination can be backed either by a compiler-managed discriminant tag **or** by explicit value/bit-pattern encoding constraints directly inside a chosen representation. This dual capability allows a single `enum` construct to serve both high-level algebraic data types (such as protocol messages or AST nodes) and zero-overhead binary formats (such as hardware instruction words or sentinel-encoded handles). Consequently, programs must never assume that every `enum` physically allocates a separate tag field beside its payload.

## Syntax

```text
enum_def -> enum id clauses? { (configuration | enum_variant | definition | statement)* }
enum_variant -> id
    | id(expr*)
    | id { struct_field* }
    | id: pattern
    | id = expr
    | id.{ enum_variant* }
```

Key syntactic distinctions:

- `id` declares a unit variant without payload.
- `id(expr*)` declares a tuple variant with positional payloads (parentheses).
- `id { struct_field* }` declares a struct variant with named fields (braces, optionally with field defaults).
- `id: pattern` declares a **pattern-encoded variant** (distinct from `id = expr`).
- `id = expr` declares an **explicit-expression-encoded variant** (distinct from `id: pattern`).
- `id.{ enum_variant* }` declares a **variant group** organizing nested leaf variants.
- Generic parameters use `where` clauses (`enum Choice where T, enabled: bool { ... }`).
- Official layout attributes (`base_type`, `width`, `discrete_tag`, `dst`) are declared exclusively through prefix attributes under `^attrs.layout.*` (see [Attributes](../../comptime/attribute.md) and [Official Attribute Keys](../../comptime/official-attribute-keys.md)). Legacy in-body `.id expr` configuration syntax is no longer used.

## Formal Specification

### Variants, Expression Encodings, and Variant Groups

1. **Closed variant set**: The set of leaf variants of an `enum` is fixed and closed at its declaration site. Ordinary variants are distinguished by a compiler-managed tag; pattern (`id: pattern`) and expression (`id = expr`) variants are distinguished by their explicit encoding constraints.
2. **Variant groups (`id.{ ... }`)**: Grouping organizes leaf variants into a hierarchy and supports whole-group matching (matching `.group` covers every descendant leaf variant in that group). A group name does **not** introduce a separate nominal type identity and cannot be instantiated as a value.
3. **Supported expression-variant domains**: An `id = expr` variant admits only encoding domains supported by the active representation mechanism (such as fixed-width integer `base_type`s and `Symbol`). The fact that the grammar accepts `expr` does **not** mean arbitrary comptime values can be encoded as enum discriminants.

### Pattern Representations

When an `enum` declares pattern variants (`id: pattern`), each pattern operates over the enum's `base_type`:

- **Bit-pattern subjects in `enum` representations**: Inside an `enum` layout definition, bit patterns may directly target `u8`, `u16`, `u32`, `u64`, `usize`, `u128`, and unsigned `ArbitrarySizedInteger` as the `base_type`. Outside enum layout declarations, bit-pattern matching on ordinary integer values still requires an explicit `'bitvec` view as specified in [BitVector Patterns](../../control-flow/pattern-matching/bitvec.md).

#### The Three-Way Pattern Variant Rule

Every pattern variant `id: pattern` has its construction and matching form determined **statically** by the size of the encoded value set matched by `pattern` and whether `pattern` introduces any named bindings. When matching a pattern variant through a pointer `*E`, the compiler reads the encoding first and delivers the decoded payload by value to each binding (for example, a 4-bit field binds as `BitVec<4>`): subsequent writes to the original enum do not alter the decoded binding, and taking `payload.ref` yields the address of that local binding rather than a pointer dependent on the original enum (the same rule applies to range payloads spanning the full encoding word):

| Category | Static Condition on `pattern` | Resulting Variant Kind | Construction & Matching Form | Domain Checking |
|---|---|---|---|---|
| **1. Unit variant** | Matches a **singleton value set** and produces **no bindings** (e.g., `invalid: 0xFFFF`, `empty: 0`, `ready: .wire_ready`, `zero: 0b0000_0000`) | Unit variant (no payload) | `E.invalid` / `.invalid` | Singleton value is fixed statically |
| **2. Single-payload tuple variant** | Matches **multiple legal encodings** and produces **no named bindings** (e.g., `at: 0..0xFFFF`, `even: 0bxxxxxxx0`, `at: 0b0 (_: BitVec<7>)`, `any: _`) | Tuple variant with 1 positional payload of type `base_type` (or `BitVec<W>` if `base_type` is omitted) | `E.at(v)` / `.at(v)` | Construction validates `v` lies in the variant's encoding domain (compile error in comptime; runtime trap on out-of-range). Use `E.try_from(raw) -> ?E` for checked conversion |
| **3. Struct variant** | Explicitly produces **named bindings**—either via an outer `as` binding (e.g., `at: (0..0xFFFF) as index`, `low: 0b0001xxxx as raw`) or named bitfields (e.g., `data: 0xA (payload: BitVec<4>)`) | Struct variant whose field names and types correspond 1-to-1 with the bindings | `E.data { payload: 5 }` / `.data { payload: p }` | Each named field validates against its bitfield/binding type and domain |

#### `discrete_tag` and Overall `width`

- **`^attrs.layout.discrete_tag`**: Places discrimination responsibility entirely on the explicitly written pattern/expression encodings. Variant distinction relies strictly on mutual exclusion of those encodings; the compiler must **never** silently append an undeclared extra tag field to hide an encoding collision.
- **`^attrs.layout.width(W)`**: Constrains the **entire** enum representation—including both discrimination bits and all payloads—not merely a tag subfield. When `^attrs.layout.base_type(B)` is specified, `B`'s representation constraints govern the layout.

### Mutual Exclusion, Coverage, and Representation Boundaries

Two distinct PTC/BV properties apply to encoded `enum`s:

1. **Mutual exclusion (disjointness)**: Determines whether any legal encoding in the `base_type` domain can match two distinct leaf variants simultaneously. Mutual exclusion is mandatory across all leaf variants (including across variant group boundaries).
2. **Coverage (exhaustiveness)**: Determines whether every legal encoding in the `base_type` domain belongs to at least one leaf variant. Coverage is separate from mutual exclusion—a valid `enum` (such as a sparse instruction decoder or a `Symbol`-encoded enum) need not cover every value of its `base_type`.

Note the boundary with guards: two bit masks that do not conflict prove full mutual exclusion even if guards exist, whereas two compatible bit masks do **not** by themselves prove that guarded patterns have a non-empty intersection.

Finally, explicit encoding rules grant **no** license for arbitrary mixed physical layouts, cross-member memory reinterpretation, or automatic payload synthesis. Every value construction must satisfy the chosen variant's own contract.

## Examples

### Inferring Type Parameters From Payloads While Preserving Value Indices

Contextual expected types combine with payload evidence to complete generic `enum` parameters without confusing type parameters and comptime value indices:

```flurry
enum Choice where T, enabled: bool {
    none,
    some(T),
}

fn keep(value: Choice<T, true>) -> Choice<T, true> where T {
    value
}

fn run() -> bool {
    let stored = keep(.some(true));
    let .some(value) = stored else { return false; }
    value
}
```

Here:

1. `keep`'s parameter type fixes the value index `enabled = true`.
2. The payload of `.some(true)` supplies `T = bool`.
3. `stored` is inferred completely as `Choice<bool, true>` without needing another argument.
4. Type inference never treats the value index `enabled` as a `Type` parameter and never equates `Choice<bool, false>` with `Choice<bool, true>`.

Positional payload expansion and named payload defaults follow the exact same rule: retain already-known contextual arguments, gather remaining parameter evidence from payload types, then verify the complete parameter domains and variant fields. Value indices can also be inferred from the **type identity** of a payload:

```flurry
struct Flag where enabled: bool {}
enum Wrapped where flag: bool { item(Flag<flag>) }

fn read(value: Wrapped<flag>) -> bool where flag: bool { flag }

fn run() -> bool {
    read(.item(Flag<true> {})) and not read(.item(Flag<false> {}))
}
```

Inference determines `flag` strictly from the static type identities `Flag<true>` and `Flag<false>`—never by reading runtime payload values. Computed parameter-pack expansions can supply this evidence as well. If neither contextual type nor payload evidence determines a value index, construction is rejected rather than guessed; conflicting values deduced for the same index from multiple fields are also rejected. Field default expressions may reference only already-determined inputs.

### Unit, Tuple, and Struct Variants with Target-Typed Shorthand

A compact drawing message protocol illustrates all three ordinary variant payload forms:

```flurry
enum Message {
    quit,
    repeat(u32),
    move_to { x: i32, y: i32 },
}

fn dispatch(message: Message) {
    message match {
        .quit => println("quit"),
        .repeat(count) => println("repeat {} times", count),
        .move_to { x: x, y: y } => println("move to ({}, {})", x, y),
    }
}

test {
    dispatch(Message.quit);
    dispatch(Message.repeat(3));
    dispatch(Message.move_to { y: 20, x: 10 });
}
```

Output:

```text
quit
repeat 3 times
move to (10, 20)
```

`repeat` constructs and matches positionally; `move_to` binds fields by name, so reversing `y: 20, x: 10` does not swap coordinates.

When the call site already establishes the expected enum type, dot-prefixed shorthand resolves directly to the matching variant:

```flurry
test {
    dispatch(.quit);
}
```

Because `dispatch` expects `Message`, `.quit` resolves to `Message.quit`. Outside a target enum context, a bare `Symbol` literal such as `.quit` does **not** automatically acquire an enum type.

For a full bit-level hardware decoding example using pattern variants, see [Fixed-Width Enum: From Instruction Encoding to Discrimination](fixed-width-enum-example.md).

### Mixing Explicit Encoded Values and Bit Patterns in One Representation

Fixed-width representations may combine `id = expr` and `id: pattern` variants inside a single `base_type`:

```flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum Packet {
    empty = 0,
    data: 0xA (payload: BitVec<4>),
}

fn encode(packet: Packet) -> u8 {
    (packet'bitvec).as(u8)
}

fn example() -> bool {
    encode(Packet.empty) == 0
        and encode(Packet.data { payload: 5 }) == 0xa5
}
```

Validation boundaries on `Packet`:

- `empty = 256` is **rejected** because `256` lies outside the `u8` `base_type` domain.
- `empty = 0xa5` is **rejected** because `0xa5` overlaps `data: 0xA (payload: BitVec<4>)`.
- Payload-less expression variants (`Packet.empty`) are still constructed and matched by variant name—they never grant implicit conversion from arbitrary `u8` values into `Packet`.
- Two distinct `enum` declarations using identical encodings remain distinct nominal types.

### Zero-Overhead Sentinel Handle Using the Three-Way Pattern Rule

Using the three-way pattern variant rule, a compact 16-bit sentinel index requires zero extra tag bytes:

```flurry
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}

fn slot_or_default(id: SlotId) -> u16 {
    id match {
        .invalid => 0u16,
        .at(index) => index,
    }
}

test {
    assumes Type.size_of(SlotId) == 2usize;
    assumes slot_or_default(SlotId.invalid) == 0u16;
    assumes slot_or_default(SlotId.at(42u16)) == 42u16;
}
```

`invalid: 0xFFFF` matches a singleton without bindings and becomes a unit variant; `at: 0..0xFFFF` matches `0..65534` without bindings and becomes a single-position tuple variant whose payload type is `u16`. Constructing `SlotId.at(0xFFFFu16)` is rejected in comptime and traps at runtime; checked construction uses `SlotId.try_from(raw) -> ?SlotId`.

### Complete Three-Way Pattern Variant Showcase (Unit, Tuple, and Struct Variants)

All three pattern variant forms can coexist in a single fixed-width `enum` whenever their value sets are mutually exclusive:

```flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum ByteFrame {
    -- 1. Singleton set, no bindings -> unit variant (ByteFrame.idle)
    idle: 0b0000_0000,

    -- 2. Multi-value set, no bindings -> single-payload tuple variant (ByteFrame.control(u8))
    control: 0b0000_0001..0b0001_0000,

    -- 3. Named binding via outer `as` -> struct variant (ByteFrame.raw_tag { raw: u8 })
    raw_tag: (0b0001xxxx) as raw,

    -- 3b. Named bitfield binding -> struct variant (ByteFrame.packet { kind: u2, payload: u4 })
    packet: 0b10 (kind: u2) (payload: u4),
}

fn describe_frame(frame: ByteFrame) -> u8 {
    frame match {
        .idle => 0u8,
        .control(code) => code,
        .raw_tag { raw: r } => r,
        .packet { kind: k, payload: p } => (k.as(u8) * 16u8) + p.as(u8),
    }
}

test {
    let a = ByteFrame.idle;
    let b = ByteFrame.control(5u8);
    let c = ByteFrame.raw_tag { raw: 0x1Au8 };
    let d = ByteFrame.packet { kind: 2, payload: 9 };

    assumes describe_frame(a) == 0u8;
    assumes describe_frame(b) == 5u8;
    assumes describe_frame(c) == 0x1Au8;
    assumes describe_frame(d) == 41u8;

    -- Checked decoding from untrusted raw u8 values uses try_from -> ?ByteFrame
    ByteFrame.try_from(0xFFu8) match {
        _? => assumes false,
        null => {},
    }
}
```

Validation boundaries on `ByteFrame`:

- `ByteFrame.control(0u8)` fails at comptime (and traps at runtime) because `0` belongs to `.idle`, not `1..16`.
- `ByteFrame.raw_tag { raw: 0x20u8 }` fails at comptime (and traps at runtime) because `0x20` violates the fixed high nibble `0b0001`.
- `ByteFrame.try_from(0xFFu8)` safely returns `null` because `0b1111_1111` matches none of the four variants.

#### Bit-Pattern Subject Exemption vs. Ordinary Integer Matching

| Position | Subject Type | Allowed Bit Pattern? |
|---|---|---|
| Inside `enum` representation (`id: pattern`) | `u8`, `u16`, `u32`, `u64`, `usize`, `u128`, unsigned `ArbitrarySizedInteger`, or `BitVec<W>` | Yes, directly via `base_type` exemption |
| Ordinary `match` / `if ... is` expression | `BitVec<W>` (e.g., `x'bitvec`) | Yes |
| Ordinary `match` / `if ... is` expression | Plain `u8` / `u32` without `'bitvec` | **Rejected**; must take explicit `'bitvec` view first |

### `Symbol`-Encoded `enum`

`Symbol` serves as a dedicated discrete encoding domain:

```flurry
comptime fn ready_code() -> Symbol { .wire_ready }

^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum WireState {
    ready = ready_code(),
    waiting: .wire_waiting,
    closed = .wire_closed,
}

fn is_ready(state: WireState) -> bool {
    state match {
        .ready => true,
        _ => false,
    }
}
```

Normative rules for `Symbol`-encoded enums:

1. Requires explicit `^attrs.layout.base_type(Symbol)` and `^attrs.layout.discrete_tag`.
2. Each leaf variant provides either a comptime-evaluable `Symbol` expression (`= expr`) or a singleton constant `Symbol` pattern (`: .sym`); variant groups are supported.
3. **No integer width or payloads**: `Symbol` has no implicit integer bit width, so combining `^attrs.layout.base_type(Symbol)` with `^attrs.layout.width(...)` is rejected, and `Symbol`-encoded variants cannot carry payloads.
4. **Nominal & disjointness rules**: `WireState.ready` encodes as `.wire_ready` while keeping nominal type `WireState`; another `enum` reusing `.wire_ready` remains a distinct type. Duplicate `Symbol` encodings within one `enum` are rejected with diagnostics naming both conflicting variants and the colliding `Symbol`. Finitely many variants never cover all `Symbol`s—unlisted symbols are not valid inhabitants.
5. **Representation table retention**: The variant-to-`Symbol` encoding table is preserved across FCU/IIR and validated at execution boundaries; runtime `Symbol` storage does not bypass the enum's legal-encoding admission check.

Rejected `Symbol`-encoded declarations:

```flurry
-- Rejected: Symbol has no integer bit width; width(...) is forbidden with base_type(Symbol)
^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
^attrs.layout.width(64)
enum BadWidthSymbol {
    ready = .wire_ready,
}

-- Rejected: Symbol-encoded variants cannot carry payloads
^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum BadPayloadSymbol {
    ready(u32),
}

-- Rejected: duplicate Symbol encoding across variants (collision on .dup)
^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum DuplicateSymbol {
    first = .dup,
    second: .dup,
}
```

### Variant Name View (`'tag_name`)

The `'tag_name` view inspects the active leaf variant's **declared name** and returns a `str`:

- For `WireState.ready`, `WireState.ready'tag_name` evaluates to `"ready"`—**never** its underlying `Symbol` encoding `"wire_ready"`.
- For grouped variants, `'tag_name` preserves the full dot-separated declaration path:

```flurry
enum Status where T {
    network.{ready(T)},
    closed,
}

fn describe(value: Status<bool>) -> str {
    value'tag_name
}

test {
    assumes describe(Status<bool>.network.ready(true)) == "network.ready";
    assumes describe(Status<bool>.closed) == "closed";
}
```

Operational semantics of `'tag_name`:

- **Single evaluation**: The operand expression is evaluated exactly once.
- **Non-moving on places**: Taking `'tag_name` of an existing local binding or field inspects only its discriminant without moving its payload, leaving the original value usable afterward. Taking `'tag_name` of an already-moved binding is rejected.
- **Temporary cleanup and independent string**: When applied to a temporary `enum` value, the temporary's payload is still cleaned up according to normal resource rules, and the returned `str` does not depend on the temporary remaining alive.
- **Stage support**: `'tag_name` works in both runtime execution and comptime invocation; the resulting `str` may be passed as a normal-form value argument or staged parameter. Closed, freezable `enum` values themselves can also be passed as explicit `comptime` parameters to ordinary functions (see [Comptime Functions](../../functions/comptime_fn.md)).

```flurry
struct NonCopyToken {
    id: u32,
}

enum Job {
    pending(NonCopyToken),
    done,
}

fn inspect_then_consume(job: Job) -> u32 {
    -- Non-moving inspection: job remains valid after reading job'tag_name
    let label: str = job'tag_name;
    println("job state: {}", label);

    -- job can still be matched and moved afterward
    job match {
        .pending(token) => token.id,
        .done => 0u32,
    }
}

fn rejected_after_move(job: Job) -> str {
    let moved = job;
    let _ = moved;
    -- Rejected: job has already been moved and cannot be inspected with 'tag_name
    job'tag_name
}
```

### Variant Group Construction and Whole-Group Matching

Variant groups organize related leaf variants inside one `enum` without creating new payload types:

```flurry
enum Event {
    network.{
        connected,
        received(u8),
        nested.{stalled},
    },
    stopped,
}

fn is_network(value: Event) -> bool {
    value match {
        .network => true,
        .stopped => false,
    }
}

fn example() -> bool {
    is_network(Event.network.connected)
        and is_network(.network.received(3))
        and is_network(.network.nested.stalled)
        and not is_network(Event.stopped)
}
```

Normative rules for variant groups:

1. **Transitive leaf coverage**: Matching `.network` covers every descendant leaf variant (`network.connected`, `network.received(_)`, and `network.nested.stalled`).
2. **No payload binding; cleanup intact**: A group pattern never binds payloads and never suppresses normal resource cleanup (`Drop`) of any payload inside matched leaf variants. To extract a payload, match the concrete leaf pattern (e.g., `.network.received(byte)`).
3. **Not a value or type**: A group name is neither a constructible value (`Event.network` is rejected) nor an independent type (`x: Event.network` is rejected).
4. **Full path-segment matching**: Membership is computed strictly by full path segments—group `a` never matches sibling group `ab`, and an empty group matches no values.
5. **Defaults, generics, and cross-group disjointness**: Nested named-field leaf variants retain their own field defaults; generic leaf variants belong to the single enclosing `enum` instance; encoding mutual-exclusion checks cross group boundaries so grouping can never hide colliding encodings.
6. **Current lowering strategy**: Whole-group patterns expand into a disjunction of leaf patterns preserving group paths and stable leaf indices. In the LLVM backend, groups whose leaf encodings are truly contiguous (including explicit contiguous constants, `usize`/fixed-word integer tags, and prefix bit patterns) or single-point complements across unit, tagged-union, niche, and fixed-encoding enums lower to equivalent unsigned range comparisons **without** reordering author-specified encodings; non-contiguous mask groups retain exact mask checks.

Rejected variant-group usages:

```flurry
-- Rejected: a group name is not a constructible value
let bad_val = Event.network;

-- Rejected: a group name is not an independent type
fn bad_param(e: Event.network) -> bool {
    true
}

-- Rejected: mutual exclusion crosses group boundaries (0x01 collides across a and b)
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum CollidingGroups {
    a.{ one = 1 },
    b.{ also_one = 1 },
}
```

#### Whole-Group Lowering Matrix

| Encoding Layout of Group Leaves | Example Group Leaves | Lowered LLVM Discrimination Strategy | Reorders Author Encodings? |
|---|---|---|---|
| Contiguous `usize`/integer tags | Leaves `0, 1, 2` | Single unsigned range check `(tag - lo) <= (hi - lo)` | No |
| Explicit contiguous constants | `10, 11, 12` | Equivalent unsigned range check `10 <= raw and raw <= 12` | No |
| Prefix bit patterns | `0b10xx_xxxx` | Equivalent range / prefix mask check | No |
| Single-point complement | All leaves except one sentinel | Single inequality `raw != sentinel` | No |
| Non-contiguous sparse masks | `0x01`, `0x10`, `0x80` | Exact leaf-disjunction mask / switch checks | No |

#### Summary of Generic Parameter Inference on `enum` Construction

| Evidence Source | Can Determine `Type` Parameter? | Can Determine Value Index? | Rejected Cases |
|---|---|---|---|
| Expected parameter / return type | Yes | Yes | Contradictory outer type |
| Payload value's static type (`Flag<flag>`) | Yes | Yes (from type identity, never runtime value) | Conflicting values from two fields |
| Computed parameter-pack expansion | Yes | Yes | Missing evidence (never guessed) |
| Declared field defaults | Uses already-determined inputs only | Uses already-determined inputs only | Forward or unresolved references |

## Design Comparison with Other Systems Languages

- **Rust**: `enum` supports unit, tuple, and struct variants with payloads, plus integer discriminants (`#[repr(u8)]`), without built-in bit-pattern discrimination directly in variant declarations. See [Rust Enumerations](https://doc.rust-lang.org/reference/items/enumerations.html).
- **C / C++**: `enum` / `enum class` name integer constants; tagged payloads require combining an `enum` with a `union` or `std::variant`. See [C++ Enumerations](https://eel.is/c++draft/dcl.enum).
- **Zig**: Provides `enum` and `union(enum)` tagged unions.

Flurry's pattern-encoded `enum` variants integrate bit-mask and range discrimination directly into the type declaration and PTC/BV checking, eliminating manual shift/mask decoding boilerplate while keeping nominal safety.

## Runtime Implementation Guidance

- **Per-leaf discrimination and payload plans**: Generate explicit discrimination conditions and payload extraction plans for every leaf variant. Ordinary tagged layouts, pattern-encoded layouts, and expression-encoded layouts each obey their own representation contract rather than forcing one uniform physical struct.
- **Semantics-preserving group optimization**: Lowering a whole-group match to an unsigned range check is valid **only** when the leaf encodings are provably contiguous and semantically identical to the leaf disjunction; the compiler must never reorder author-mandated pattern or expression encodings to manufacture contiguity.
- **Construction/discrimination symmetry**: Construction and discrimination must share the exact same encoding domain and validity predicates.

## Compiler Implementation Guidance

1. **Build the closed variant tree**: Assign stable leaf indices and full dot-separated group paths.
2. **Classify variant syntax**: Separate unit, tuple, struct, pattern (`:`), expression (`=`), and group (`.{ ... }`) forms, applying the three-way rule to every pattern variant.
3. **Resolve layout attributes**: Determine `base_type`, overall `width`, and `discrete_tag` constraints, checking incompatibilities (such as `base_type(Symbol)` with `width(...)` or payloads).
4. **Validate domains and payloads**: Check that every expression and pattern operates within the legal `base_type` domain and that every payload satisfies its own type contract.
5. **Discharge mutual exclusion and coverage**: Verify pairwise mutual exclusion across all leaf variants (crossing group boundaries) and perform coverage queries where required.
6. **Emit plans**: Generate symmetric construction, discrimination, `'tag_name`, and payload extraction plans.
7. **Verify group lowering equivalence**: Confirm any range-comparison lowering matches the exact leaf set.

#### Fast Path vs. General Residuals

Pure fixed-width bit-mask variants use the `BV` fast path (`((v1 XOR v2) AND (m1 AND m2)) != 0`). Patterns with arbitrary user guards or non-fixed widths preserve PTC residuals according to the solver protocol. General multi-element matching automata and stream parsing follow their own dedicated specifications and are never replaced by a single fixed-width SAT query.

### Comprehensive `enum` Acceptance Test Matrix

A conforming compiler implementation should verify every dimension below when validating `enum` declarations, patterns, and lowering:

| Test Area | Positive Case | Negative / Boundary Case |
|---|---|---|
| **Three-way pattern rule** | Singleton (`0xFFFF`) -> unit; binding-free range (`0..0xFFFF`) -> tuple(`u16`); `as` / named bitfield -> struct | Out-of-domain construction traps at runtime and fails at comptime |
| **Mutual exclusion** | Opposite fixed bits or distinct integer/`Symbol` constants | Overlapping bit masks, colliding `id = expr` and `id: pattern`, cross-group collisions |
| **`Symbol` encoding** | `base_type(Symbol)` + `discrete_tag` + comptime `Symbol` exprs/patterns + groups | Combining with `width(...)`, adding payloads, duplicate `Symbol`, assuming exhaustive `Symbol` coverage |
| **`'tag_name` view** | Returns `"network.ready"` (declared path, not `Symbol` encoding), non-moving on locals | Rejects moved bindings; drops temporary payloads while returning independent `str` |
| **Variant groups** | Whole-group `.network` covers nested leaves; `a` does not match `ab` | Constructing `Event.network`, using `Event.network` as a type, empty group matching any value |
| **Generic inference** | Payload type infers `T` and value index (`Flag<flag>`) | Missing evidence guessed, conflicting value indices across fields, runtime value used as index |
| **LLVM lowering** | Contiguous encodings lower to unsigned range checks without reordering | Non-contiguous masks stay exact; author-mandated bit encodings never reordered |

### Explicit Attribute Compatibility Table for `enum`

| Attribute Combination | Valid? | Normative Effect |
|---|---|---|
| No layout attributes | Yes | Compiler-chosen discriminant tag (with niche optimization where applicable) |
| `^attrs.layout.base_type(uN)` + `^attrs.layout.discrete_tag` | Yes | Zero extra tag; discrimination strictly via mutually exclusive patterns/exprs in `uN` |
| `^attrs.layout.base_type(uN)` + `^attrs.layout.width(N)` | Yes | Total representation (including payloads) equals `N` bits matching `uN` |
| `^attrs.layout.base_type(u16)` + `^attrs.layout.width(8)` | **No** | Width conflict with `base_type` |
| `^attrs.layout.base_type(Symbol)` + `^attrs.layout.discrete_tag` | Yes | Discrete `Symbol` encoding table (unit leaf variants only) |
| `^attrs.layout.base_type(Symbol)` + `^attrs.layout.width(...)` | **No** | `Symbol` has no integer bit width |

### Nested Generic Variant Defaults and Leaf Scoping

When a generic `enum` contains grouped struct variants with default field values, each leaf variant's defaults resolve inside the enclosing `enum`'s instantiated generic parameters:

```flurry
enum Packet where T {
    control.{
        ping { retries: u32 = 3u32, tag: T },
        reset,
    },
    data(T),
}

fn default_ping_retries() -> u32 {
    let p = Packet<bool>.control.ping { tag: true };
    p match {
        .control.ping { retries: r, tag: _ } => r,
        .control.reset => 0u32,
        .data(_) => 0u32,
    }
}

test {
    assumes default_ping_retries() == 3u32;
}
```

All leaf variants (`control.ping`, `control.reset`, and `data`) belong to the single nominal instance `Packet<bool>`, and matching `.control` covers both `control.ping` and `control.reset` while still running any required cleanup on `tag: T`.

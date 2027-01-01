# Flurry & Luna

**Languages:** English · [简体中文](README.zh-CN.md)

**Flurry** is a native systems programming language built for zero-overhead performance, static memory safety, direct hardware control, strong abstraction, and full-stack programmability. It compiles straight to machine code with no garbage collector or hidden runtime. **Luna (`luna`)** is Flurry's single-binary compiler and developer toolchain—bringing compilation, package management, testing, formatting, semantic queries, LSP, and MCP together in one executable.

---

## Code at a Glance: RFC 3629 UTF-8 Decoding

In Flurry's standard library ([`library/std/text/utf8.fl`](library/std/text/utf8.fl)), UTF-8 decoding is expressed directly with bit vectors (`BitVec<N>`) and pattern-variant `enum`s—mirroring the RFC 3629 bit layout without hand-coded shift-and-mask tables:

```flurry
-- Variable-length (1..=4 byte) DST pattern enum mirroring RFC 3629 bit for bit
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
^attrs.layout.dst
pub enum Utf8CodePoint {
    one:   0b0     (ascii: BitVec<7>),
    two:   0b110   (ys: BitVec<5>) 10 (zs: BitVec<6>),
    three: 0b1110  (xs: BitVec<4>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
    four:  0b11110 (ws: BitVec<3>) 10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
}

impl Utf8CodePoint {
    pub fn decode(*self) -> ?Tuple<u32, usize>
    where
        outcomes read(self),
    {
        self'dst_deref match {
            .one   { ascii }          => (ascii.as(u32), 1usize),
            .two   { ys, zs }         => {
                let cp = (ys ++ zs).as(u32);
                return null while cp < 0x80u32;
                (cp, 2usize)
            },
            .three { xs, ys, zs }     => {
                let cp = (xs ++ ys ++ zs).as(u32);
                return null while cp < 0x800u32;
                utf16_unit(cp'bitvec[0..16].as(u16)) match {
                    .high_surrogate { payload: _ } or .low_surrogate { payload: _ } => null,
                    _ => (cp, 3usize),
                }
            },
            .four  { ws, xs, ys, zs } => {
                let cp = (ws ++ xs ++ ys ++ zs).as(u32);
                return null while cp < 0x10000u32 or cp > 0x10FFFFu32;
                (cp, 4usize)
            },
            _ => null,
        }
    }
}
```

Every construct here lowers directly to tight byte loads, shifts, and bitmasks. The layout attributes (`^attrs.layout.*`) declare `Utf8CodePoint` as a dynamically sized view over 1 to 4 contiguous `u8` elements; each variant defines its exact bit prefix and `BitVec<N>` payload slices; `self'dst_deref match` loads only as many bytes as the leading prefix authorizes; `ys ++ zs` concatenates fixed-width bit vectors without manual shift math; `outcomes read(self)` statically states that `decode` only reads through `self`; and `?Tuple<u32, usize>` is a native optional value with no wrapper enum overhead.

---

## Zero-Overhead Foundations: Dependent Parameters, Runtime-Dependent Types & Static Safety

Flurry's libraries build directly on three core mechanisms in the type system: compile-time dependent parameters backed by staged constraint analysis, runtime-dependent types for zero-overhead resource handles, and static memory safety with no garbage collector.

### `println`: Dependent Parameter Types & Staged PTC Analysis

In Flurry, `println` is an ordinary library function in [`library/std/fmt/arguments.fl`](library/std/fmt/arguments.fl), not a macro or compiler magic. Its signature uses a **dependent parameter type**: the type of the variadic tail `...varargs` is computed at compile time from the value of the first parameter `format`:

```flurry
-- library/std/fmt/parse.fl
pub pure comptime fn argument_domains(self) -> meta.List<Type> {
    let display_field = refines { Itself :- Display } Any;
    let debug_field   = refines { Itself :- Debug } Any;
    -- Append `display_field` for `{}` and `debug_field` for `{format: .debug}`...
}

pub pure comptime fn Parse(format: str) -> R: Type
where
    ensures Type.predicates.is_tuple(R),
{
    Tuple<.Es = parse_valid_plan(format).argument_domains()>
}

-- Simplified signature from library/std/fmt/arguments.fl
pub fn println(comptime format: str, ...varargs: defer Parse(format)) -> !DecideConsoleErr(console, E) void
```

Notice how `argument_domains` builds each placeholder slot as `refines { Itself :- Display } Any` (or `Debug`): a wildcard type narrowed by a trait requirement. That lets a single `println("id={}, data={format: .debug}", id, data)` accept completely different concrete types in each position while still rejecting any argument that lacks the required trait at compile time.

Inside [`write_fmt_tuple_impl`](library/std/fmt/arguments.fl), the compiler checks the generic body **at definition time**—before any concrete format string exists—using staged PTC (Propositional Type Constraints) analysis. Because `Parse` guarantees `ensures Type.predicates.is_tuple(R)`, the compiler can prove `values'tuple_indexed` is valid up front. Inside the loop, each `inline if T :- Debug` or `inline if T :- Display` check narrows what the compiler knows about `T` within that branch, so `write_debug_with_format(value.ref, ...)` and `value.fmt(...)` type-check directly with no casts or dynamic dispatch:

```flurry
fn write_fmt_tuple_impl(output: *W, comptime format: str, values: defer Parse(format)) -> !W.Err void
where
    W :- ByteWriter,
    requires separated(values'reach, output),
{
    const packed: meta.List<str> = FormatPlan.compile_packed(format);
    inline for (i, value) in values'tuple_indexed {
        const base: Integer = i * 3;
        output.write_str(str_at(packed, base))!;
        const field_fmt: str = str_at(packed, base + 1);
        const is_debug: bool = str_at(packed, base + 2) == "1";
        const T = value'type;
        inline if is_debug {
            inline if T :- Debug { write_debug_with_format(value.ref, output, field_fmt)!; }
        } else {
            inline if T :- Display { value.fmt(output, .format = field_fmt)!; }
        }
    }
    output.write_str(str_at(packed, packed.len() - 1))
}
```

When a caller supplies a concrete format string—even one returned by another `pure comptime fn`—instantiation resolves `Parse(format)` into exact per-slot constraints, checks every placeholder and argument statically, and unrolls the loop into direct monomorphized writes into a stack line buffer flushed in a single OS syscall. Nothing parses the format string at runtime and nothing touches the heap.

### `Allocator`: Runtime-Dependent Types ([`std.mem`](library/std/mem/allocator.fl))

Systems code routinely mixes a global allocator with scoped arenas, fixed buffers, or custom pools, yet storing an allocator pointer inside every container bloats `Vec`, `String`, and `Box` across the entire program. Flurry addresses this with **runtime-dependent types**: a live runtime allocator pointer (`arena.ref`) becomes part of the container's static type via a `quote` parameter rather than a struct field:

```flurry
use std.mem.{AllocErr, ArenaAllocator};
use std.prelude.*;

-- Default global allocator: 24 bytes (ptr + len + cap), infallible push
var nums = Vec<u32>.new();
nums.push(1u32);
nums.push(2u32);

-- Scoped arena: STILL 24 bytes in memory, fallible (!AllocErr), O(1) bulk cleanup
fn fill_in_arena(arena: *ArenaAllocator) -> !AllocErr usize {
    var scoped = Vec<u32, .A = ArenaAllocator, .allocator = arena>.new();
    assumes Type.size_of(scoped'type) == 24usize;
    scoped.push(10u32)!;
    scoped.push(20u32)!;
    scoped.len()
}
```

On a 64-bit machine, both `nums` and `scoped` are 24 bytes. The runtime allocator handle travels through the type's environment and `Drop` delivery plan instead of widening every vector in memory. Because the allocator binding's identity is tracked in the type itself, two containers backed by different arenas have distinct static types and cannot be accidentally swapped or merged, and `std.mem` can adapt the return error row directly from the allocator identity:

```flurry
pub pure comptime fn DecideAllocErr(quote allocator: lift Type.vars.Any) -> meta.List<Type> {
    if Id<allocator> == Id<DefaultAllocator.default> { [] } else { [AllocErr] }
}
```

With `DefaultAllocator.default`, `DecideAllocErr` evaluates to `[]`, keeping everyday code clean and aborting on OOM; with an `ArenaAllocator` or `FixedBufferAllocator`, the exact same container API automatically returns `!AllocErr`, requiring callers to handle exhaustion explicitly. On x86-64 Linux, `SystemAllocator` itself is backed by a zero-`libc` segregated slab allocator (`MimAllocator`) built directly over `mmap`/`mremap`.

### Hardware Control & Compile-Time Memory Safety

Low-level layout and hardware controls live inside the same type system: byte- and bit-packed structs (`^attrs.packed.{byte,bit}`), fixed-width and discrete-tag pattern enums, niche-packed optionals (such as a 4-byte `?WidgetId`), `BitVec<N>` bit algebra, `std.simd`, volatile memory access (`^attrs.mem.volatile`), and C ABI interop (`^attrs.abi(.c)`).

Memory safety is verified statically at zero runtime cost. Values are move-by-default (`Once`, an affine resource model) with deterministic reverse-order `Drop`, partial moves, memory views, and reachability types (`&src T`). When a container hands out a pointer tied to its backing storage—such as `Graph.node_weight` returning `&graph.node_storage() ?*u32`—any operation that may reallocate that storage invalidates the view at compile time ([`packages/graph_kit/tests/stale/src/lib.fl`](packages/graph_kit/tests/stale/src/lib.fl)):

```flurry
var graph = Graph<u32, u32>.new();
let a = graph.add_node(1u32);
let prior = node(graph.ref, a).unwrap(); -- &graph.node_storage() ?*u32
let _ = graph.add_node(2u32);            -- may reallocate node storage
prior.*                                  -- compile-time error [E7302]
```

```text
[E7302] Error: use of invalidated memory view: backing storage of local `graph` may have been reallocated or killed
 15 │     let prior = node(graph.ref, a).unwrap();
    │                      ────┬──── memory view into local `graph` created here
 16 │     let _ = graph.add_node(2u32);
    │             ──────────┬───────── backing storage of local `graph` may be reallocated or cleared here
 17 │     prior.*
    │     ───┬─── backing storage of local `graph` may have been reallocated or killed
```

When raw addresses, syscalls, or FFI are required, Flurry keeps safety boundaries explicit: `normal` (checked by default), `unsafe` (opt-in blocks and functions), and `verified` (machine-checked `requires`/`ensures`/`decreases` contracts, automated bounds proving, and Lean 4 formal semantics artifacts in [`formal/`](formal/README.md)) coexist inside one codebase.

---

## Library Design Examples

Flurry's expressiveness shows up most clearly when building libraries. The five packages below—all real libraries in [`packages/`](packages/README.md)—illustrate how partial specialization, CMTT staged code generation, compile-time reflection, extended calls, algebraic effects, and Flurry's typed attribute system come together in practice.

### 1. Partial Specialization & Uniform Upper-Level Interfaces ([`json_kit`](packages/json_kit/README.md))

Serialization libraries often struggle to keep their public interface uniform while still specializing hot paths for primitives, vectors, inline strings, and custom decoders. In Flurry, any trait—from standard value traits like `Clone`, `Copy`, `Eq`, `Hash`, and `Debug` to domain traits like `Serialize<format>` and `Deserialize<format>`—can have one or more named, parameterized `derive fn` strategies (and an optional default deriver). Building on that general mechanism, [`ecosystem/serialization`](ecosystem/serialization/README.md) defines format-parameterized traits and typed field attributes (`^serialization.attrs.{rename,skip,skip_if_null}`), while `json_kit` supplies selectable derivation strategies:

```flurry
use json_kit.{JsonString, deserialize_json, from_json, json_schema, serialize_json, without_allocation};
use serialization.{Deserialize, Schema, Serialize};
use std.prelude.*;

struct User {
    ^serialization.attrs.rename("user_id")
    pub id: u64,
    ^serialization.attrs.skip
    internal_token: u32,
    ^serialization.attrs.skip_if_null
    pub nickname: ?JsonString,
    pub name: JsonString,
}

derive Serialize<.json>.use(without_allocation) for User;
derive Deserialize<.json>.use(from_json) for User;
derive Schema<.json>.use(json_schema) for User;

struct StrictConfig { host: String, port: u16, addr: Address }
derive Serialize<.json>.use(serialize_json(.wrap_key = "config")) for StrictConfig;
derive Deserialize<.json>.use(deserialize_json(.deny_unknown_fields = true, .max_depth = 16usize)) for StrictConfig;
```

What holds the ecosystem together beneath that uniform API is Flurry's **structural partial specialization** (ranked by implementation precision). Inside [`packages/json_kit/src/codec.fl`](packages/json_kit/src/codec.fl), a general **Precision 0** blanket bridge connects *any* user type implementing Tier-2 `Deserialize<.json>` (or `Serialize<.json>`) into `json_kit`'s internal `JsonDecode` / `JsonEncode` pipeline—and inside that bridge, compile-time trait probing (`inline if T :- CursorDeserialize<...>`, `inline if T :- InPlaceDeserialize<...>`) automatically upgrades types that support direct cursor streaming, zero-`sret` in-place writes into `MaybeUninit<Self>`, or multi-slot batch decoding:

```flurry
-- Precision 0 blanket bridge: any non-pointer type implementing Tier-2 `Deserialize<.json>`
-- plugs straight into `JsonDecode` without changing any upper-level call sites.
impl JsonDecode for T
where
    T: Type,
    requires not Type.predicates.is_pointer(T),
    requires T :- Deserialize<.json>,
{
    fn decode_json_raw(reader: *JsonRawReader, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr Self {
        inline if T :- CursorDeserialize<.json, JsonRawReader> {
            T.as(CursorDeserialize<.json, JsonRawReader>).deserialize_cursor(reader, DecodeBudget.at(depth, max_depth))
        } else {
            let budget = DecodeBudget.at(depth, max_depth);
            if T.as(Deserialize<.json>).try_deserialize_cursor(reader, budget)! is value? do {
                return value;
            }
            let saved_pos = unsafe { skip_ws_ptr(reader.position(), reader.end_ptr()) }
            decode_custom_deserialize_fallback(T, reader, saved_pos, depth, max_depth)
        }
    }

    fn decode_json_into(reader: *JsonRawReader, out: *Self, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr void {
        inline if T :- InPlaceDeserialize<.json, JsonRawReader> {
            T.as(InPlaceDeserialize<.json, JsonRawReader>)
                .deserialize_into(reader, DecodeBudget.at(depth, max_depth), unsafe { out.cast_ptr(MaybeUninit<Self>) })
        } else {
            let val = Self.decode_json_raw(reader, depth, max_depth)!;
            unsafe { out.write_ptr(val); }
        }
    }
}

-- Precision 1 specialization: `Vec<T>` overrides the blanket impl and further
-- specializes scalar array fast paths (`i64`, `f32`/`f64`) transparently.
impl JsonDecode for Vec<T, .A = A, .allocator = alloc>
where
    T: Type, requires T :- JsonDecode,
    A: Type, requires A :- Allocator, quote alloc: lift *A,
{
    fn decode_json_raw(reader: *JsonRawReader, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr Self {
        ...
        inline if T == i64 { return decode_vec_i64_fast<A, alloc>(reader); }
        inline if T == f32 or T == f64 { return decode_vec_float<T, A, alloc>(reader, depth); }
        ...
    }
}
```

Because Precision 1 implementations (`bool`, `String`, `JsonString`, `JsonStr`, `?T`, `Vec<T>`, `Box<T>`) cleanly override the Precision 0 blanket bridge without coherence conflicts, every optimization stays completely invisible at the upper API boundary. Callers always write `from_json_str(T, text)` or nest arbitrary `Vec<User>`, `?StrictConfig`, and custom types implementing `Deserialize<.json>`—while underneath, `json_kit` dispatches to SIMD number scanners, compile-time PEXT perfect-hash key tables, batch `MaybeUninit<Self>` decoding, or fallback document slicers automatically.

At the same time, callers retain full control over trade-offs per type and per field: choosing `without_allocation` for direct-to-writer streaming, `from_json` for fast single-pass decoding, or `deserialize_json(.deny_unknown_fields = true, .max_depth = 16usize)` for strict validation; mixing mutable `String`, 23-byte inline `JsonString`, and zero-copy `JsonStr`; and swapping in `ArenaAllocator` or `FixedBufferAllocator` without touching the upper-level protocol.

---

### 2. CMTT Staged Code Construction ([`regex_engine`](packages/regex_engine/))

Regular expressions usually force a split between slow runtime bytecode VMs and external build scripts that emit source files. [`regex_engine`](packages/regex_engine/) uses Flurry's **CMTT (Contextual Modal Type Theory) staged code construction** together with `TuplePatternView` so static patterns compile into typed, monomorphized native decision trees right inside ordinary `match` arms—computing exact capture types (`str` for mandatory groups, `?str` for optional groups) at compile time ([`compiler/luna/tests/fcu_tuple_pattern_view_e2e.rs`](compiler/luna/tests/fcu_tuple_pattern_view_e2e.rs)):

```flurry
use regex_engine.staged.RegexMatcher;

fn route_uri(uri: str) -> i32 {
    let matcher = RegexMatcher.new(uri);
    matcher match {
        (
            "(ssh)://([^@/?#]+)@([^:/?#]+):([0-9]+)(/[^?#]*)(?:[?]([^#]*))?",
            protocol, user, host, port, path, params,
        ) => {
            -- `protocol..path: str`; `params: ?str` distinguishes absent (`null`) from empty (`""`)
            params match {
                q? => if q.is_empty() { 12i32 } else { 11i32 },
                null => 10i32,
            }
        },
        (
            "(https?)://([^:/?#]+)(?::([0-9]+))?(/[^?#]*)(?:[?]([^#]*))?",
            protocol, host, port, path, params,
        ) => {
            -- `port: ?str`, `params: ?str`
            if protocol == "https" and port.is_none() { 20i32 } else { 21i32 }
        },
        ("(\\d{4})-(\\d{2})-(\\d{2})", year, month, day) => 30i32,
        _ => 0i32,
    }
}

-- Nested sub-patterns match directly on the inferred `str` / `?str` capture types:
fn filter_pair(text: str) -> i32 {
    RegexMatcher.new(text) match {
        ("(a)(b)?", "a", "b"?) => 1i32,
        ("(a)(b)?", "a", null) => 2i32,
        _ => 0i32,
    }
}
```

Invalid regex syntax, dynamic non-constant pattern strings in slot 0, or a mismatch between capture group count and tuple pattern arity are all rejected at compile time.

Under the hood, [`packages/regex_engine/src/staged.fl`](packages/regex_engine/src/staged.fl) implements `TuplePatternView for RegexMatcher` by quoting a typed expression fragment `< matcher: RegexMatcher |- ?RegexCaptureType(pattern) >` for each match arm, while [`packages/regex_engine/src/ct_codegen.fl`](packages/regex_engine/src/ct_codegen.fl) constructs the automaton itself as typed CMTT fragments—such as `< frame: *TdfaFrame<K> |- ?u32 >`, read as "an expression producing `?u32` given a runtime binding `frame: *TdfaFrame<K>` in scope." Rather than concatenating untyped source strings, `compile_tdfa_step` determinizes the regex into a Tagged-DFA at compile time, quotes elementary transitions like `'(null)` or `'(frame.byte.* < pivot)`, and folds every state and byte edge into balanced `O(log S) × O(log E)` branch trees:

```flurry
-- packages/regex_engine/src/ct_codegen.fl
comptime fn compile_tdfa_step(pattern: str) -> < frame: *TdfaFrame<K> |- ?u32 > where K: usize {
    let plan = ct_compile_plan(pattern, .track_captures = true);
    if not plan.ok { compilation.err(plan.err_msg); }

    let none_u32: < frame: *TdfaFrame<K> |- ?u32 > = '(null);
    var state_codes: List<(< frame: *TdfaFrame<K> |- ?u32 >)> = [];
    var state_pivots: List<u32> = [];
    var s: u32 = 0u32;
    while s < plan.dfa_state_count {
        var edge_codes: List<(< frame: *TdfaFrame<K> |- ?u32 >)> = [];
        var edge_pivots: List<u8> = [];
        -- Quote each byte-range condition and capture-register update into a typed fragment...
        state_codes.push(fold_tdfa_byte_tree<K>(edge_codes, edge_pivots, none_u32));
        state_pivots.push(s);
        s += 1u32;
    }
    fold_tdfa_state_tree<K>(state_codes, state_pivots, none_u32)
}
```

Then in [`packages/regex_engine/src/staged.fl`](packages/regex_engine/src/staged.fl), `run_tdfa_whole` binds the runtime `frame` into the staged code fragment with `~[frame = frame]<step>` and `~[frame = frame]<finish>`. Because every code fragment was type-checked against `< frame: *TdfaFrame<K> |- ... >`, splicing cannot introduce unbound variables or type mismatches, and the compiler optimizes the spliced branch tree directly into native machine code:

```flurry
-- packages/regex_engine/src/staged.fl
fn run_tdfa_whole(input: str, comptime pattern: str) -> &input ?RegexCaptureType(pattern) {
    const K: usize = ct_plan_cap_slots(pattern);
    const step = compile_tdfa_step<K>(pattern);
    const finish = compile_tdfa_finish<K>(pattern);

    var storage = TdfaFrame<K>.new();
    let frame = storage.ref;
    while frame.position.* < input.len() {
        let b? = input.byte(frame.position.*.as(u64)) else { return null; }
        frame.byte.* = b;
        let next? = ~[frame = frame]<step> else { return null; }
        frame.state.* = next;
        frame.position.* += 1usize;
    }
    return null while not ~[frame = frame]<finish>;
    materialize_capture_tuple<K>(pattern, input, frame.cap_start, frame.cap_end, frame.cap_set)
}
```

Notice the engineering trade-offs packed into one library: static patterns pay compilation time once to get zero-heap-allocation native matchers, `&input` zero-copy capture slices, and exact `RegexCaptureType(pattern)` tuples (automatically falling back from Tier-1 TDFA to a monomorphized, linear-time, ReDoS-immune Pike-NFA when a pattern requires ambiguous backtracking semantics such as `(a*)a`); meanwhile, dynamic patterns supplied at runtime remain served by `Regex.compile(pat)` in the same package.

---

### 3. Declarative CLI Parsing & Typed Field Attributes ([`cli_kit`](packages/cli_kit/README.md))

In `cli_kit`, a command-line schema starts from ordinary structs annotated with typed attributes from [`ecosystem/cli`](ecosystem/cli/README.md). Public field names supply default long options, `bool` fields act as switches, `?T` fields are optional, `Vec<T>` collects repeated values, field initializers supply defaults, and nested optional structs declare subcommands:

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

struct Run {
    ^cli.attrs.positional(0usize)
    pub input: String,
    ^cli.attrs.forward
    pub args: Vec<String>,
}

struct Tool {
    ^cli.attrs.shared
    pub verbose: bool,
    ^cli.attrs.subcommand
    pub run: ?Run,
}

let build = Command<Build>.parse_line("-j8 --verbose a.fl b.fl")!;
let tool  = Command<Tool>.parse_line("run file.fl --verbose -- -x")!;
```

Flurry's attribute system (`^expr`) evaluates every annotation into a typed compile-time `meta.Object` attached to the declaration or field—there is no stringly-typed macro parsing step. Inside [`cli_kit/src/command.fl`](packages/cli_kit/src/command.fl), `validate` is an ordinary `pure comptime fn` that reflects over `T.fields()` and queries `f.attrs().get(.cli_short, char)` or `f.attrs().has_key(.cli_subcommand)` directly, rejecting invalid short flags, duplicate option names, or non-contiguous positionals during compilation via `meta.compilation.err(...)`:

```flurry
pure comptime fn validate(T: Type) -> usize {
    let fields = T.fields();
    var count = 0usize;
    for i in 0..fields.len() {
        let f = fields[i];
        let attr = f.attrs();
        if attr.get(.cli_short, char) is short? do {
            if short.as(u32) > 127u32 or short == '-' or short == '=' {
                meta.compilation.err("expected an ASCII short option")
            }
        }
        if attr.has_key(.cli_subcommand) and not Type.predicates.is_optional(f.Type()) {
            meta.compilation.err("subcommands require optional records")
        }
    }
    count
}
```

At runtime, `decode_level` uses `meta.StructInit<T>` and `inline for` over `T.fields()` to populate each field statically—dispatching subcommands through `Child`, `?T`/`Vec<T>` through `inline if F :- Argument`, scalars through `ArgValue<.gnu>` or `FromStr`, and defaults through `f.default_entry()`. Because the attribute schema lives in Tier-2 `ecosystem/cli`, data types annotate their CLI metadata once without binding to a specific parser engine; and when an application needs dynamic subcommand registration or multi-level routing (like `luna` itself), `cli_kit` exposes `CommandTree<Action>` and `CommandSpec`, allowing typed option structs to be mounted onto runtime nodes with `tree.options(node, T)`.

---

### 4. Compile-Time Checked SQL & Type-Generating Queries ([`sql_kit`](packages/sql_kit/README.md))

Database libraries often push developers into a binary choice between raw SQL strings—where parameter typos appear only at runtime—and heavy ORMs that hide query cost behind allocations and rigid types. [`sql_kit`](packages/sql_kit/README.md) uses extended calls, compile-time string scanning, `^database.attrs.column("alias")` metadata, and `meta.StructBuilder` type synthesis to layer four entry points inside one package:

```flurry
use sql_kit as sql;
use std.prelude.*;

struct Person {
    pub id: i64,
    ^database.attrs.column("full_name")
    pub name: String,
    pub email: ?String,
}
struct Sale { pub person: i64, pub amount: i64 }

-- 1. Static SQL: `:name` bindings checked against the `{ ... }` record at compile time
let person = db.one { Person, "SELECT * FROM people WHERE id = :id", id: 42i64 }!;

-- 2. Typed table builders over a declarative schema
const App = sql.Schema { people: Person }
let page = conn.tables(App).people.all {
    id: sql.ge(1),
    name: sql.like("A%"),
    email: sql.is_null(),
    sql.order_by { sql.desc(.name), sql.asc(.id) },
    sql.limit(20),
}!;

-- 3. Comptime SQL projection: validates joins/groups and synthesizes the result row struct
const p = sql.relation(Person, "people", .alias = "p");
const s = sql.relation(Sale, "sales", .alias = "s");

const Ranking = sql.Select {
    sql.from(p),
    sql.left_join(s, s.col(.person).eq_col(p.col(.id))),
    sql.select {
        customer: p.col(.name),
        total: sql.sum(s.col(.amount)),
        sales: sql.count(),
    },
    sql.filter { s.col(.amount).ge(.minimum) },
    sql.group_by { p.col(.id), p.col(.name) },
    sql.take_rows(.max_rows),
}

let rows = Ranking.all { conn.ref, minimum: 5, max_rows: 10 }!;
```

In [`sql_kit/src/plan.fl`](packages/sql_kit/src/plan.fl), `comptime fn parameters(sql: str)` scans static SQL literals during specialization—skipping `--` / `/* ... */` comments and quoted identifiers or strings—and checks every `:name` slot one-to-one against the anonymous record passed in `{ ... }`, turning missing or unused parameters into compile-time errors while executing an allocation-free parameter plan at runtime.

For `sql.Select`, [`sql_kit/src/projection.fl`](packages/sql_kit/src/projection.fl) runs as a `pure comptime fn` returning a `Type`: it reads each struct's `^database.attrs.column` mappings, verifies relation aliases, join column types, and `GROUP BY` / `HAVING` rules, lifts columns from `left_join` relations into `?T`, builds a fresh result struct with `meta.StructBuilder`, and returns `Query<b.Build(), sql>`:

```flurry
comptime fn Projected(e: Expr, nullable: meta.List<str>) -> Type {
    if known(nullable, e.source) and not Type.predicates.is_optional(e.ty) { ?e.ty } else { e.ty }
}

pub pure comptime fn Select(...parts: meta.List<Clause>) -> Type {
    -- Fold and validate FROM / JOIN / WHERE / GROUP BY / HAVING / ORDER BY / LIMIT...
    var projection = "";
    var b = meta.StructBuilder.new(.name = meta.str_to_symbol(row_name));
    for alias in fields.keys() {
        let e? = fields.get(alias, Expr) else { meta.compilation.err("expected a SQL expression") }
        if (aggregated or grouped.len() > 0) and not e.aggregate and not known(grouped, e.sql) {
            meta.compilation.err("projection requires a grouping key")
        }
        b.add_field(alias, Projected(e, nullable));
        let sep = if projection.is_empty() { "SELECT " } else { ", " }
        projection = concat(projection, sep, e.sql, " AS ", quoted(meta.symbol_to_str(alias)));
    }
    let sql = concat(projection, source, condition, grouping, post, ordering, take, skip);
    Query<b.Build(), sql>
}
```

Each tier keeps its cost explicit: static SQL avoids scratch allocations altogether; table calls spend a small scratch SQL buffer for fluent CRUD with compile-time checked field names and `if_present` filters; `sql.Select` generates both the SQL string and exact result struct (and composes further via `Ranking.subquery("ranked")`); and `dynamic` handles queries constructed at runtime. For row consumption, `rows` decodes owned values while `views` borrows SQLite's internal text and blob buffers per step without allocating—relying on Flurry's `nonescaping_args` contract so borrowed `str` and `Slice<u8>` fields cannot escape the visitor callback:

```flurry
struct PersonView { pub id: i64, pub name: str, pub email: ?str }

let people = db.views { PersonView, "SELECT id, name, email FROM people ORDER BY id" }!;
people.each(inspect)!; -- callback statically verified against `nonescaping_args`
```

---

### 5. Declarative UI, Effect Attributes & Coroutine Widgets ([`silver_gui`](packages/silver_gui/) & [`silver_widgets`](packages/silver_widgets/README.md))

In [`silver_gui`](packages/silver_gui/), declarative widget trees are written as ordinary Flurry expressions with custom unit literals and ambient theme injection:

```flurry
fn build_dashboard_view(title: str, progress_val: f32, show_badge: bool, spring_slot: u32) -> #[theme_ctx] UiNode {
    vbox {
        padding: 12.0f32,
        gap: 10.0f32,
        width: 320px,
        height: 200px,
        panel {
            padding: 12.0f32,
            gap: 8.0f32,
            label { title, font_px: 16u16, tag: 10u32 }#,
            show_if(show_badge, label { "Vulkan-First", font_px: 12u16, tag: 11u32 }#),
            progress { progress_val, width: 260px, height: 10px, tag: 12u32 }#,
        }#,
        hbox {
            gap: 10.0f32,
            align_items: AlignItems.center,
            button { "Deploy", tag: 101u32, spring_slot: spring_slot }#,
            button { "Cancel", tag: 102u32 }#,
            spacer(),
        },
    }
}

-- Supply the ambient theme once at the root without prop drilling:
let view = build_dashboard_view("Silver GUI", 0.72f32, true, spring)# {
    theme_ctx() => dark,
}
```

None of `vbox`, `hbox`, `panel`, `label`, or `button` is a macro. In [`silver_gui/src/dsl.fl`](packages/silver_gui/src/dsl.fl), each widget is a regular function taking a variadic children collector (`VariadicCollector`) and an extended property collector (`ExtendedVariadicCollector`). When a caller writes `vbox { padding: 12.0f32, width: 320px, ... }`, the compiler packs the named properties into an anonymous record type `Ps`, and `WidgetProps<kind>` reflects over `Ps` at compile time—rejecting mismatched properties (`grid_cols` on a `vbox`, `font_px` on a non-text widget) with targeted compile errors, and writing every valid property directly into flat `UiProps` / `LayoutStyle` fields with zero runtime property maps:

```flurry
pub fn vbox(...children: UiChildren, ...props: WidgetProps<.vbox>) -> &children UiNode {
    var p = props.props;
    p.style.mode = LayoutMode.flex;
    p.style.direction = FlexDirection.column;
    UiNode { projection: null, decoration: null, kind: UiNodeKind.container, props: p, text: String.new(), children: children.items }
}

impl ExtendedVariadicCollector for WidgetProps<kind> where kind: Symbol {
    fn extended_variadic_collect(_tmp: *Tmp<Ps>, properties: Ps) -> Self where Ps {
        var p = UiProps.default();
        const names = meta.reflection.record_field_names(Ps);
        inline for i in 0..names.len() {
            const key: Symbol = names[i];
            inline if key == .grid_cols and kind != .grid {
                meta.compilation.err("grid_cols requires a grid")
            }
            inline if (key == .font_px or key == .color) and kind != .label and kind != .button {
                meta.compilation.err("text properties require a label or button")
            }
            -- Dispatch directly into flat `UiProps` / `LayoutStyle` fields at compile time.
        }
        WidgetProps<kind> { props: p }
    }
}
```

The rest of Silver shows how Flurry's attribute system extends seamlessly from domain metadata (`^cli.attrs.*`, `^serialization.attrs.*`, `^database.attrs.*`) to compiler execution semantics (`^attrs.layout.*`, `^attrs.effects.*`). Ambient theming is marked `^attrs.effects.direct_passing pub effect theme_ctx() -> Theme;`, telling the compiler to pass the theme straight down the call stack with zero continuation overhead. Unit suffixes like `320px` and `10px` are ordinary `LiteralInto` conversions returning `Dimension`, and stack-local reactive state (`State<T>.new(initial, slot, mask) -> &initial &mask Self`) ties its lifetime statically to a 64-bit `DirtyMask` so repeated writes in one frame coalesce into a single layout and render pass.

Only where a widget genuinely needs multi-step suspension—such as drag controllers, multi-phase gestures, or stateful lifecycles—does Silver use a single-shot resumable algebraic effect (`#widget_wait`), turning event-driven state machines into straightforward sequential loops while keeping deterministic RAII `Drop` on unmount ([`silver_gui/src/tests.fl`](packages/silver_gui/src/tests.fl)):

```flurry
fn widget_with_raii_guard(dropped_flag: *bool, clicks: *u32) -> #widget_wait CoroutineStep {
    let _guard = UnmountProbe { dropped_flag: dropped_flag }
    while true {
        pull_event()# match {
            .click => clicks.* = clicks.* + 1u32,
            .unmount => return CoroutineStep.done,
            _ => {},
        }
    }
    CoroutineStep.done
}
```

---

## Full-Stack Programmability

The libraries above draw heavily on Flurry's call protocols, partial specialization, reflection, compile-time types, and CMTT—and those sit inside a deliberately full-stack programmable architecture spanning from surface syntax all the way down to target compilation pipelines:

| Layer | Flurry Mechanisms | Best Suited For |
|---|---|---|
| **Frontend Syntax** | **Template macros** & **construction macros** (AST, PEG grammars, token streams, raw source) | Extending surface syntax and embedding domain-specific grammars that go beyond call/record shapes |
| **Call, Attribute & Literal Protocols** | `VariadicCollector`, `ExtendedVariadicCollector`, `LiteralInto`, `case` pattern views, named defaults, typed `^attrs.*` / domain attributes | Declarative trees, query/CLI schemas, custom units, compiler hints, and fluent APIs with full type inference |
| **Semantic & Type Metaprogramming** | `comptime fn`, dependent parameters, PTC staged analysis, structural partial specialization, reflection, `StructBuilder` / `StructInit`, pluggable `derive fn` (grounded in two-level type theory) | Compile-time validation, type synthesis, format checking, transparent fast-path specialization, and competing Tier-3 strategies over Tier-2 protocols |
| **Staged Code Generation** | **CMTT** (`<ctx \|- T>`) typed code quotes for expressions, patterns, and match arms | Specializing automata, regex matchers, and parsers into typed native code |
| **Optimization & Target Pipelines** | `pattern enum`, `BitVec<N>`, algebraic program synthesis, **pipeline projection** | Exposing domain structure to optimizers and targeting specialized hardware or custom compilation pipelines |

---

## Quick Start

### Prerequisites

- **Rust (nightly)**: The Stage-0 toolchain uses Rust 2024 edition (see [`Cargo.toml`](Cargo.toml)).
- **LLVM**: Native builds and native `luna test` dynamically load `libLLVM` in-process (or fall back to `llvm-as` / `opt` / `llc` and the system linker). Frontend checking (`luna check`), formatting (`luna fmt`), and `luna lsp` work without LLVM.
- **Python 3** *(optional)*: Used by helper and benchmark scripts under `development/` and `demos/`.

### Build `luna`

```sh
cargo build --release -p luna
```

Or use the repository wrapper script (isolated Cargo cache; outputs to `target/cargo/release/luna`):

```sh
python3 -B development/cargo.py build --release -p luna
```

### Try It Out

```sh
# 1. Type-check and run an example against the six builtin sysroot packages
./target/release/luna check development/examples/host-println.fl --sysroot library
./target/release/luna run development/examples/host-println.fl --sysroot library

# 2. Run native tests on comptime StructBuilder reflection
./target/release/luna test development/examples/sysroot-edited-struct.fl --sysroot library

# 3. Run package test suites from the flurry-infra workspace
./target/release/luna test packages -p cli_kit
./target/release/luna test packages -p regex_engine

# 4. Format code, inspect IR, or start language/agent servers
./target/release/luna fmt --emit stdout development/examples/host-println.fl
./target/release/luna dump development/examples/host-println.fl --sysroot library --emit iir
./target/release/luna lsp --stdio --sysroot library
./target/release/luna mcp --stdio --sysroot library
```

*(If you built with `development/cargo.py`, replace `./target/release/luna` with `./target/cargo/release/luna`.)*

### Editor Setup (VS Code & Tree-sitter)

The official VS Code extension ([`eco/vscode-flurry`](eco/vscode-flurry/README.md)) provides full TextMate syntax highlighting, semantic tokens, live diagnostics, go-to-definition, find references, rename (`F2`), hover docs, completions, snippets, and formatting powered by `luna lsp`. It uses a self-contained Node.js JSON-RPC client and needs **no `npm install` step**.

1. **Build `luna`** (from the repository root):
   ```sh
   cargo build --release -p luna
   # or with the repository wrapper script (outputs to target/cargo/release/luna):
   python3 -B development/cargo.py build --release -p luna
   ```

2. **Install the extension locally into VS Code** (symlink into `~/.vscode/extensions/` and reload VS Code):
   ```sh
   ln -sfn "$(pwd)/eco/vscode-flurry" ~/.vscode/extensions/flurry-lang.vscode-flurry-0.2.1
   ```
   Or launch an Extension Development Host directly without symlinking:
   ```sh
   code --extensionDevelopmentPath="$(pwd)/eco/vscode-flurry" "$(pwd)"
   ```

3. **Configure VS Code** *(optional—when left empty, the extension auto-discovers `luna` in `target/cargo/{release,debug}`, `target/{release,debug}`, and `PATH`, as well as `library/`)*:
   ```json
   {
     "flurry.anar.enable": true,
     "flurry.anar.path": "/absolute/path/to/luna/target/release/luna",
     "flurry.anar.sysroot": "/absolute/path/to/luna/library",
     "flurry.format.enable": true
   }
   ```
   To run against the self-hosting Neo compiler instead of Stage-0, build `compiler-neo/luna` and point `flurry.anar.path` to that binary (see [`eco/vscode-flurry/README.md`](eco/vscode-flurry/README.md)). You can verify the live LSP handshake at any time with:
   ```sh
   LUNA_BIN=./target/release/luna node eco/vscode-flurry/test/smoke_test.js
   ```

For Neovim, Helix, Zed, and Emacs, a complete Tree-sitter grammar and highlight/indent/fold/tag queries live in [`eco/tree-sitter-flurry`](eco/tree-sitter-flurry/README.md).

### CLI Overview

Run `luna --help` or `luna <command> --help` for full options and examples.

| Group | Subcommands | Purpose |
|---|---|---|
| **Build & Run** | `check`, `build`, `run`, `test`, `comptime` | Type-check, build executables/objects/bitcode, run binaries, execute native or reference tests, and invoke `comptime fn` |
| **Packages** | `new`, `init`, `add`, `tree`, `lock`, `metadata`, `clean` | Create and manage packages/umbrellas (`package.fl`), lockfiles (`luna.lock`), dependency trees, and caches |
| **Inspection & Refactoring** | `outline`, `query`, `inspect`, `expand`, `explain`, `eval`, `refactor`, `dump`, `demangle`, `symbolize` | Query symbols/types/impls, inspect verification summaries, expand macros, explain diagnostic codes, refactor across files, and dump AST/HIR/IIR/LLVM/assembly |
| **Formatting & Servers** | `fmt`, `lsp`, `mcp` | Source formatting (`flurryfmt.fl` and `--%` directives), LSP 3.17 editor integration, and Model Context Protocol server |

---

## Repository Structure

This repository contains over one million lines of Flurry source code spanning the standard library, protocol layers, infrastructure packages, standalone applications, and the self-hosting compiler.

| Directory | Description |
|---|---|
| [`compiler/`](compiler/) | Stage-0 `luna` compiler and toolchain in Rust (27 crates: frontend, FCU elaboration/comptime/verification, IIR, codegen, formatter, LSP, and CLI) |
| [`compiler-neo/`](compiler-neo/README.md) | Self-hosting `luna` compiler in pure Flurry (26-package DAG, including a native optimization/linking pipeline and LLVM backend adapter) |
| [`library/`](library/README.md) | 6 builtin sysroot packages (`builtin`, `meta`, `attrs`, `build`, `std`, `verification`) and [`language-items.conf`](library/language-items.conf) |
| [`ecosystem/`](ecosystem/README.md) | 27 official Tier-2 thin protocol packages (`lang.flurry.*`: serialization, HTTP, async runtime, database, crypto, tensors, FFI/plugin ABI, and more) |
| [`packages/`](packages/README.md) | 99 Tier-3 infrastructure and library packages in the `flurry-infra` umbrella (`json_kit`, `regex_engine`, `cli_kit`, `sql_kit`, `silver_*`, arenas, interning, diagnostics, parsers, graph/dataflow, LLVM/object/DWARF kits, and more) |
| [`demos/`](demos/README.md) | 5 standalone CLI corpus applications (`freight`, `rollup`, `relief`, `folio`, `catalog`) plus 9 Silver GUI desktop demos under [`demos/silver/`](demos/README.md#silver-gui-桌面示例) |
| [`eco/`](eco/README.md) | Editor tooling: Tree-sitter grammar ([`tree-sitter-flurry`](eco/tree-sitter-flurry/README.md)) and VS Code extension ([`vscode-flurry`](eco/vscode-flurry/README.md)) |
| [`formal/`](formal/README.md) | Lean 4 formal semantics, verification condition models, and proof replay artifacts |
| [`docs/`](docs/README.md) & [`i18n/zh-CN/docs/`](i18n/zh-CN/docs/README.md) | Bilingual language specification, compiler architecture, program synthesis, and engineering style guides |
| [`tutorial/`](tutorial/README.md) & [`i18n/zh-CN/tutorial/`](i18n/zh-CN/tutorial/README.md) | 32-chapter progressive bilingual Flurry tutorial organized across five layers (L0–L4) |
| [`tests/`](tests/language/README.md) & [`development/`](development/README.md) | Language, bootstrap, and allocator regression suites, runnable examples, and developer automation scripts |

---

## Documentation & Learning

- **Language Tutorial (32 Chapters)**: [`tutorial/README.md`](tutorial/README.md) ([简体中文](i18n/zh-CN/tutorial/README.md))
- **Language Specification**: [`docs/README.md`](docs/README.md) ([简体中文](i18n/zh-CN/docs/README.md)) · [`docs/introduction.md`](docs/introduction.md)
- **Sysroot & Three-Tier Ecosystem**: [`library/README.md`](library/README.md) · [`library/STRUCTURE.md`](library/STRUCTURE.md) · [`ecosystem/README.md`](ecosystem/README.md) · [`packages/README.md`](packages/README.md)
- **Self-Hosting Compiler & Applications**: [`compiler-neo/README.md`](compiler-neo/README.md) · [`demos/README.md`](demos/README.md)
- **Formal Semantics & Editor Tooling**: [`formal/README.md`](formal/README.md) · [`eco/README.md`](eco/README.md)
- **Compiler Architecture & Contributor Notes**: [`development/README.md`](development/README.md)

---

## License & Acknowledgments

This project is licensed under the **Mozilla Public License Version 2.0 (MPL-2.0)**; see [`LICENSE`](LICENSE).

Third-party dependencies, external ABI/specification references, derived data tables, and algorithmic or academic attributions are documented in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

---

## Project Status

- **Platform support**: Currently tested only on **x86_64 Linux** (`x86_64-linux-gnu`). Other architectures and operating systems are untested and not yet supported.
- **Research status**: Flurry and `luna` are still under active **research and experimental development**. Language semantics, standard library APIs, compiler internals, and binary/package formats may change without notice. **Do not use in production.**
- **Feedback**: External feedback, bug reports, minimal reproductions, and design discussions are very welcome!

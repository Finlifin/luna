# Dynamic Interfaces and Environments

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/dynamic-interfaces.md)

## Overview

Static dispatch resolves the concrete callee at compile time with zero indirection, but many real-world patterns—such as heterogeneous collections, plugin registries, and runtime-configured pipelines—require invoking interface operations without knowing the concrete underlying type statically. A **dynamic interface** (`dyn Trait`) hides the concrete type behind a uniform callable boundary while keeping every calling-convention, storage, resource, and cleanup contract explicit.

Hiding a concrete type does **not** erase the runtime dependencies its implementation relies on, such as an allocator or backing context. Those dependencies are therefore tracked and delivered alongside the dispatch entry points through Flurry's closure-environment qualification.

## Syntax

```text
trait_object_type -> dyn expr
dyn_cast -> expr.dyn(expr)
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
```

The trait expression `expr` in `dyn expr` and `.dyn(expr)` must resolve to a legal **complete trait instance**. Dynamic encapsulation preserves all existing ownership, pointer, reachability, and environment rules: `.dyn(...)` neither implicitly moves a borrowed value nor extends the lifetime of any referenced object.

## Formal Definition

### Encapsulation Conditions (Dynamic Compatibility)

Creating a dynamic interface packages four components: the hidden subject, the selected implementation evidence, the dynamically callable dispatch entries, and any required runtime environment. Every operation exposed through the dynamic interface must have an executable calling convention and concrete representation for its arguments and results.

Four strict rules determine which trait members are callable dynamically:

1. **No runtime dispatch of comptime-only operations**: Comptime-only methods cannot become runtime dispatch entries directly. They may run *before* encapsulation to fix associated values, generated code, or layout metadata, but a caller cannot execute an arbitrary compile-time query through a runtime vtable.
2. **Resolved or sealed associated items**: Every associated item referenced by dynamically callable methods must be fixed in the complete interface instance, supplied through an established dependency relationship, or remain sealed together with the hidden subject. The compiler never replaces an unknown associated item with `Any` to conceal a missing runtime representation.
3. **No uninstantiated polymorphic method entries**: A method declaring its own unresolved clause parameters must discharge its required instances and calling conventions at an allowed boundary. Registering a single bare function pointer cannot fulfill arbitrary future type arguments; any operation lacking a deliverable runtime entry cannot be invoked through that dynamic interface.
4. **Full environment deliverability**: Every environment dependency required by any dynamically callable entry must be valid and deliverable at the point of encapsulation and across every boundary the dynamic value crosses.

| Trait Member Kind | Dynamically Callable on `dyn Trait`? | Condition / Reason |
|---|---|---|
| Ordinary runtime method with concrete/fixed signature | **Yes** | Entry point, receiver, args, return, and environment all have runtime representation |
| Comptime-only method (`comptime fn` / comptime-phase only) | **No** | May compute metadata before `.dyn(...)`, never dispatched via runtime vtable |
| Method with unfixed associated type not sealed with `Self` | **No** | Cannot synthesize missing ABI layout via `Any` |
| Method with open generic clause parameters | **No** (unless instantiated at boundary) | Single runtime entry pointer cannot cover arbitrary future type args |
| Method returning `Self` | **Yes** (with re-encapsulation & caller storage) | Re-sealed into `dyn Trait` using dispatch-table layout/cleanup metadata |
| Method taking another `Self` parameter | **Only with same-`Self` proof** | Two `dyn Trait` values do not automatically share concrete `Self` |

#### Error/Effect Row Covariant Narrowing, Object Safety, and Contract Conformance

Three additional rules keep static checking (`luna check`) and dynamic vtable construction (`luna build`) strictly consistent:

1. **Covariant narrowing with automatic widening thunks**: A trait `impl` method may covariantly narrow its error row or effect row relative to the trait declaration (for example, implementing `-> !BigErr T` with `-> T`, `-> ![ErrA, ErrB] T` with `-> !ErrB T`, or `-> #op T` with `-> T`). Whenever such an `impl` is encapsulated via `.dyn(Trait)`, vtable construction **must** automatically synthesize a lightweight widening adapter thunk matching the trait's exact ABI signature rather than rejecting the narrowed method at codegen time.
2. **Unified object-safety checking**: Dynamic compatibility rules (no comptime-only entries, no unfixed associated types, no open generic method parameters, and valid supertrait closure) are enforced uniformly by a single authoritative check across type annotations (`*dyn Trait`), supertraits, associated types, and `.dyn(...)` coercions.
3. **Liskov contract conformance**: Trait `impl` methods must satisfy Liskov substitutability against the trait's `requires` and `ensures` clauses (preconditions may only weaken; postconditions may only strengthen) so callers through `T :- Trait` or `*dyn Trait` can rely on the trait contract modularly.

### Representation, Environments, and Resource Ownership

#### Borrowed Dynamic Views (`*dyn Trait`)

Applying `.dyn(Reading)` to a pointer to an existing object (`gauge.ref.dyn(Reading)`) produces a borrowed dynamic view of type `*dyn Reading`:

- **Size**: Exactly **two `usize` words**—one carrying the data pointer and one carrying the dispatch-table entry pointer.
- **Resource semantics**: `*dyn Reading` is `Copy`, does not extend the referent's lifetime, does not execute the hidden object's `Drop`, and cannot consume the hidden subject by value.
- **Indirection**: A pointer to a borrowed view itself (`**dyn Reading`) occupies only **one pointer** (`1 usize`).

#### Environment-Qualified Dynamic Views (`%c *dyn Trait`)

When the selected implementation requires an additional runtime environment (for example, a captured allocator or context handle), encapsulation infers the qualified type `%c *dyn Trait`:

- Only when the required environment is empty may the `%c` qualification be elided to bare `*dyn Trait`.
- Any non-empty environment must be actually delivered alongside the dynamic value; the total size of `%c *dyn Trait` depends on how that environment is carried, rather than silently enlarging the 2-`usize` borrowed view.

#### Owning Dynamic Containers

Owning a type-erased value requires explicit storage and cleanup responsibility. For example, `Box<dyn Reading, .allocator = a>` stores the hidden concrete object, invokes its `Drop` via the dispatch table on destruction, and releases its storage back to the original allocator `a`.

Any user or standard container that upholds the same storage, environment, move, and cleanup contracts works identically with `dyn Trait`. The compiler verifies those contracts structurally and never grants hard-coded privileges based on a container's name.

#### Cross-Boundary Environment Validity

Whenever a dynamic interface value crosses a function or scope boundary, every runtime environment required by its callable methods must remain valid. An invalidated environment can never be silently repaired by substituting a different object that happens to share the same type.

#### Summary of Dynamic Representation Forms

| Form | Size | `Copy`? | Runs Target `Drop`? | Carries Non-Empty Environment? | Typical Role |
|---|---|---|---|---|---|
| `*dyn Trait` | `2 * usize` (data ptr + dispatch ptr) | Yes | No | No (empty environment only) | Short-lived borrowed dynamic view |
| `**dyn Trait` | `1 * usize` (pointer to view) | Yes | No | No | Indirect reference to an existing borrowed view |
| `%c *dyn Trait` | Depends on `%c` carrier + `2 * usize` view | Depends on `%c` | No (subject owned elsewhere) | Yes (delivered explicitly via `%c`) | Borrowed dynamic view whose impl needs runtime context |
| `Box<dyn Trait, .allocator = a>` | Owner storage handle + dispatch metadata | No (`Once`) | Yes (via dispatch table, then frees to `a`) | Yes (allocator `a` + any impl environment) | Heap-owned type-erased object across scopes |

### `Self` Results and `Self` Parameters

#### Returning `Self` Through a Dynamic Interface

A method returning `Self` produces a new value of the same hidden concrete type. When invoked through a dynamic interface:

1. **Re-encapsulation**: The concrete result is immediately re-sealed together with its implementation evidence and required environment into the corresponding dynamic interface; the hidden concrete type never leaks to the caller as a bare known return type.
2. **Contract-faithful dependencies**: The result's environment dependencies follow the method's contract rather than blindly duplicating the receiver's environment. For example, a `clone`-like method that creates a fresh dependency delivers the new dependency's relationship, whereas one that reuses an allocator preserves that allocator's runtime identity.
3. **Explicit caller-supplied storage**: Because the caller does not know the concrete size of `Self` statically, the caller must supply storage via one of two legal mechanisms:
   - Deliver the result into an owning container parameterized by an explicit allocator; or
   - Allocate an in-place local result slot in the caller's scope sized and aligned using metadata from the dispatch table. The caller receives a borrowed view into that local slot, the slot's owner runs cleanup through the dispatch table upon scope exit, and reachability checking rejects any attempt to let a reference to the local slot escape.
   - The compiler **never** implicitly selects a global allocator to house a dynamic `Self` result.

#### Lifecycle of a Local `Self`-Return Result Slot

When a caller invokes a `Self`-returning method on a borrowed view without routing the result into an explicit-allocator container, execution proceeds in four explicit steps:

1. **Query layout**: Read the hidden concrete type's `size` and `align` from the receiver's dispatch table.
2. **Reserve local slot**: Allocate uninitialized storage matching `(size, align)` within the caller's stack frame / local scope.
3. **Construct in place**: Pass the out-pointer to the dynamic method entry, which initializes the concrete `Self` value directly into that slot and returns a borrowed dynamic view (plus any updated environment qualification) pointing to it.
4. **Scoped cleanup**: When the caller's scope exits (normally or via early return/error), the slot owner invokes the hidden type's `Drop` entry from the dispatch table and reclaims the local storage. Reachability analysis statically prevents returning or storing a pointer into this local slot beyond its scope.

#### Accepting `Self` Parameters Through a Dynamic Interface

A method taking an additional `Self` parameter (for example, `fn compare(*self, other: *Self) -> bool`) requires proof that both arguments share the **exact same** hidden concrete type and required dependency relations. Holding two values both typed `*dyn Trait` proves only that both implement `Trait`, not that their hidden `Self` types coincide. Without static or runtime-verified evidence establishing identity, the call is rejected rather than performing an unchecked cast.

### Implementation Stability and Devirtualization

A dynamic interface binds its implementation permanently at the point of `.dyn(...)` encapsulation. Subsequent lexical imports, newly visible same-named members, or alternative adaptation paths in downstream scopes never cause the runtime to re-select a different implementation.

Conversely, if static analysis proves that a dynamic value originates from a single known concrete implementation, the optimizer is permitted to devirtualize and emit a direct call; Flurry guarantees dynamic *semantics*, not that every `dyn` call must pay indirect call overhead.

## Common Examples

### Borrowed Dynamic Views Over Heterogeneous Local Objects

Two distinct local types share a single `Reading` interface and are passed as borrowed `*dyn Reading` views without heap allocation:

```flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 {
        100
    }
}

fn show_dynamic(reading: *dyn Reading) {
    println("{}", reading.read());
}

test {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_dynamic(gauge.ref.dyn(Reading));
    show_dynamic(fixed.ref.dyn(Reading));
}
```

This prints `27` and `100`. Encapsulating `gauge.ref` via `.dyn(Reading)` follows receiver adaptation to locate `Reading for Gauge` without requiring a separate `impl Reading for *Gauge`. When `show_dynamic` returns, `gauge` and `fixed` remain owned and managed by the enclosing test scope.

### Rejected Example: Escaping Borrowed Dynamic View

Type erasure via `dyn` never weakens reachability or lifetime checking:

```flurry
-- Continuing Gauge and Reading from above; rejected.
fn dangling_reading() -> *dyn Reading {
    let local = Gauge { value: 5 }
    local.ref.dyn(Reading)
}
```

The returned `*dyn Reading` still depends on `local`, which is destroyed when `dangling_reading` exits. A dynamic interface may cross a boundary only when its subject is legitimately transferred in an owning container or backed by an outer-scope environment that outlives the return.

### Re-Encapsulating a `Self` Return Value

Using a self-contained duplication trait with no external resources:

```flurry
trait Duplicate {
    fn duplicate(*self) -> Self;
    fn code(*self) -> u32;
}

struct CodeValue {
    value: u32,
}

impl Duplicate for CodeValue {
    fn duplicate(*self) -> Self {
        Self { value: self.value.* }
    }

    fn code(*self) -> u32 {
        self.value.*
    }
}

test {
    let original = CodeValue { value: 9 }
    let source = original.ref.dyn(Duplicate);
    let copied = source.duplicate();
    println("{} {}", source.code(), copied.code());
}
```

This outputs `9 9`. `source` borrows `original`, whereas `copied` borrows a newly constructed `CodeValue` placed in a caller-local result slot sized from `source`'s dispatch table. When the test scope exits, the local slot cleans up `copied` through the dispatch table. (`Duplicate` illustrates `Self` returns specifically and does not replace `Clone`'s full resource contract.)

### Preserving Closure Environments Across Dynamic Relays

Generic code forwarding a dynamic interface must preserve any attached environment qualification:

```flurry
fn relay_reading(reading: %c *dyn Reading) -> %c *dyn Reading
where c: Type.vars.Closure
{
    reading
}
```

When `c` is empty, `%c *dyn Reading` simplifies to `*dyn Reading`. When `c` is non-empty, the environment travels with the return value; `relay_reading` cannot unconditionally strip `%c` and return bare `*dyn Reading`.

### Rejected Example: Mixing Distinct Hidden `Self` Parameters

```flurry
trait SameKindEq {
    fn same_eq(*self, other: *Self) -> bool;
}

-- Rejected: `lhs` and `rhs` may hide completely different concrete types.
-- fn compare_any(lhs: *dyn SameKindEq, rhs: *dyn SameKindEq) -> bool {
--     lhs.same_eq(rhs)
-- }
```

Because `lhs` and `rhs` carry independent existential `Self` types, the compiler rejects `lhs.same_eq(rhs)` unless proof establishes that both refer to the same hidden concrete type and compatible dependency identities.

### Rejected Examples: Comptime-Only and Uninstantiated Generic Members

Members that lack a deliverable runtime calling convention cannot be dispatched through a runtime dynamic view:

```flurry
trait MixedProtocol {
    fn runtime_id(*self) -> u32;

    comptime fn schema_name() -> str;

    fn echo(*self, value: U) -> U where U;
}

struct Device {
    id: u32,
}

impl MixedProtocol for Device {
    fn runtime_id(*self) -> u32 { self.id.* }
    fn echo(*self, value: U) -> U where U { value }
    comptime fn schema_name() -> str { "device" }
}

fn inspect(dev: *dyn MixedProtocol) -> u32 {
    -- Valid: concrete runtime signature with deliverable entry point.
    let id = dev.runtime_id();

    -- Rejected: comptime-only member cannot be dispatched through a runtime vtable.
    -- let _ = dev.schema_name();

    -- Rejected: open generic method `echo` has no single runtime entry covering arbitrary `U`.
    -- let _ = dev.echo(id);

    id
}
```

### Owning Dynamic Objects with an Explicit Allocator

When a type-erased object must outlive the scope that constructed it, store it in an owning container parameterized by an explicit runtime-dependent allocator:

```flurry
fn consume_boxed_reading(
    item: std.mem.Box<dyn Reading, .A = A, .allocator = allocator>,
) -> u32
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    let reading = item.read();
    -- When `item` leaves scope, `Box` invokes the hidden type's `Drop` via the
    -- dispatch table and returns the backing allocation to `allocator`.
    reading
}
```

The owned `Box` carries the hidden concrete subject, the dispatch table for `Reading` (including the hidden subject's `Drop` entry), and the runtime identity of `allocator`. Because the allocator identity is fixed in the type parameter, releasing `item` in another scope cannot accidentally free into a different allocator.

### Supertrait Evidence and Implementation Stability Across Scopes

Because a dynamic interface packages the implementation evidence resolved at the `.dyn(...)` site, supertrait capabilities remain available through the dynamic view and cannot be hijacked by unrelated names or later imports:

```flurry
trait Named {
    fn name(*self) -> str;
}

trait Report :- Reading + Named {
    fn report(*self) {
        println("{}: {}", self.as(Named).name(), self.as(Reading).read());
    }
}

impl Named for Gauge {
    fn name(*self) -> str { "gauge" }
}

impl Report for Gauge {}

fn print_report(item: *dyn Report) {
    -- Dispatch table carries verified entries for `Report` as well as supertraits
    -- `Reading` and `Named`, all pinned to the implementation fixed at `.dyn(Report)`.
    item.report();
    println("raw={}", item.as(Reading).read());
}

test {
    let gauge = Gauge { value: 42 }
    print_report(gauge.ref.dyn(Report));
}
```

Even if the caller module of `print_report` defines or imports another trait that also has a `read` method, `item.as(Reading).read()` and `item.report()` always execute the exact `Gauge` entries captured when `gauge.ref.dyn(Report)` was constructed.

## Key Differences from Rust, Zig, C, and C++

Rust enforces strict `dyn`-compatibility rules that reject ordinary `Self`-returning methods from dynamic dispatch; Flurry supports `Self` returns dynamically via re-encapsulation backed by dispatch-table layout metadata and explicit caller storage, provided representation, entry points, and environments are all deliverable. See [Rust dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility).

In C, developers assemble data pointers paired with function-pointer tables manually; Zig constructs explicit interface structs by hand; C++ provides `virtual` member functions tied to class inheritance layouts, whose object model and return conventions differ from Flurry's standalone nominal implementations and environment-qualified existential views. See [C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), [Zig documentation](https://ziglang.org/documentation/master/), and [C++ virtual functions](https://eel.is/c++draft/class.virtual).

## Runtime Implementation Design Guidance

- **Dispatch descriptor capabilities**: Every dynamic descriptor must support at least four operations: accessing the hidden subject, invoking each dynamically exposed method entry, obtaining any required environment, and running subject cleanup (plus layout size/alignment queries where `Self` returns or owning containers require them).
- **2-`usize` borrowed-view guarantee**: `*dyn Trait` must obey the exact two-`usize` size contract; internal field order and vtable table layout remain implementation-defined. Extra environments are carried via the enclosing `%c` closure representation, never packed into an undeclared variable-width borrowed view.
- **`Self`-return calling convention**: Dynamically dispatched `Self`-returning entries must accept caller-provided result storage (via an out-pointer to a local slot or an authorized allocator mechanism) and never secretly allocate from a global allocator without permission.
- **Cleanup discipline**: A borrowed `*dyn Trait` must never invoke the target object's destructor; an owning wrapper must guarantee cleanup along every normal, error, and unwinding exit path.

## Compiler Implementation Guidance

Dynamic interface elaboration proceeds in six steps:

1. **Resolve concrete implementation**: Select the complete trait instance and subject implementation, computing all substitutions and dependency requirements.
2. **Check member dynamic representability**: Verify argument, return, associated-item, and environment representability for every dynamically exposed member, rejecting comptime-only and uninstantiated polymorphic entries.
3. **Transform `Self` signatures**: Re-encapsulate `Self` outputs with matching evidence and storage obligations; enforce concrete-identity proof obligations on `Self` inputs.
4. **Verify ownership and environment carrier**: Validate how the subject is held and cleaned up; whenever non-empty environment dependencies exist, infer `%c *dyn Trait` and reject dangling or target-erased environments.
5. **Emit dispatch metadata**: Generate the dispatch entry descriptor and carrier plan, preserving each method's error rows, effect rows, and result-dependency summaries.
6. **Verify call sites and optimize**: Check dynamic call sites against the same descriptor; devirtualize whenever static analysis proves a unique concrete target.

Acceptance testing must verify at least six scenarios beyond bare vtable lookup:

1. Environment-free dynamic method calls;
2. Dynamic calls sharing an outer-scope runtime dependency;
3. Escape rejection for borrowed pointer-based dynamic views;
4. `Self`-return re-encapsulation with local-slot cleanup;
5. Rejection of mixing distinct hidden `Self` parameters across two `dyn` values;
6. Rejection of comptime-only methods as runtime dynamic dispatch entries.

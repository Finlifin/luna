# Flurry compiler bootstrap

Build this package with Rust Luna on Linux x86-64. The resulting compiler
collects signatures before lowering bodies and calls
LLVM-C through [llvm_kit](../../packages/llvm_kit/README.md). It verifies
the module and emits a native object without invoking another compiler.

```sh
luna build compiler/bootstrap --sysroot library -o /tmp/luna-stage1
/tmp/luna-stage1 check example.fl
/tmp/luna-stage1 run example.fl
/tmp/luna-stage1 build example.fl -o /tmp/example
/tmp/luna-stage1 build example.fl --emit object -o /tmp/example.o
python3 -B compiler/bootstrap/compare.py "$(command -v luna)" /tmp/luna-stage1
```

The comparison checks frontend acceptance and global names with llvm-nm,
links each object with clang and checks process results and rejection
behavior. It does not require identical diagnostic text.

Build the Rust reference from this branch. It includes fixes to default
method dispatch, quote carrier checks and specification result checking.
A successful comparison covers the listed programs. Self-hosting additionally
requires the generated compiler to build this entire package, including
its dependencies, and to reproduce those results with the next compiler.

Parenthesized calls in type expressions use the comptime evaluator.
A free function can bind type clauses separately from its ordinary
parameters. Explicit, named and defaulted type inputs use the existing
clause binder. The evaluator checks each generic body with rigid inputs,
then substitutes the supplied inputs at the call. Scalar clauses support
integers, booleans and strings. String identity uses the decoded bytes.

A function can forward a Type parameter, construct a nominal type from
it or return an integer or boolean argument. Integer literals are
checked against the parameter domain. Angle brackets retain the
application head. A quoted pointer input carries its runtime identity into
type applications and type comparisons. An opaque lifted input can forward
that identity without gaining access to pointee data. Type list results
for conditional error rows remain open.

Associated pure comptime functions can bind a named function with type
clauses. A call on a concrete nominal receiver selects its implementation
before evaluating the ordinary arguments, including symbol literals.
Calls through open trait bounds and anonymous associated closures remain open.

Runtime array literals use the fixed array binding exported through the
sysroot. An explicit type supplies the element type and length. A nonempty
literal can also infer both. The backend inserts each element in source
order into an LLVM array. The comparison suite checks a returned array
through a C pointer. Static array initialization and dispatch through
the Index protocol remain open.

Typed module constants with integer, boolean and nested record values are available
to runtime expressions. A pointer constant can refer to one of these
declarations via `N.ref`. The compiler keeps this binding outside the
comptime value domain. Reachable address uses share a read-only LLVM
global named after the referent. Constants can also belong to a
non-generic record or enum, including
through a transparent alias.

Module-level `static` declarations with explicit types and supported
comptime initializers use writable LLVM globals. Each address, including
one held by a pointer constant, refers to the same storage across functions.
Reads and writes contribute to the global memory root. Integer compound
assignments on locals, static places and dereferenced pointers evaluate
their destination once. Uninitialized storage, array initializers, TLS,
volatile accesses and per-static outcome bounds remain open.

A `quote p: lift *T` clause can bind a local address or immutable
pointer. The caller tracks identity in nominal type arguments and loans.
Specializations use numbered holes and receive pointers after the ordinary
runtime arguments. This preserves record layout and shares code across
different local owners. The FL3 environment uses erased pointer slots and
the delivery signature retains the concrete pointee. A global pointer
constant also works as a quote or nominal default.
Its target declaration supplies identity, including for aliases. It needs
no hidden parameter and only emits storage when the address is used.
Function and method clause defaults can use earlier inputs after inference.
Calls through trait bounds use the declared member's inputs during open
checking. The selected implementation supplies the concrete inputs when
specializing the call. By-value quotes and runtime environments nested in
generic type arguments still need delivery support.

This frontend accepts signed and unsigned integers of 8, 16, 32 and 64
bits, isize, usize, bool and str in signatures. Nonnegative integer
literals accept binary, octal, decimal and hexadecimal notation,
separators and integer suffixes. Without a suffix, a known target type
or the left operand supplies the width, falling back to i32. General
integer inference and unary minus remain open. The .as(T) suffix accepts
integer and boolean inputs for conversion to an integer type.

Functions and inherent methods accept optional runtime parameters. Callers
supply overrides by name. Explicit inputs are evaluated in source order
before missing defaults are supplied in declaration order. Supported
defaults are integer, boolean and string literals, null, unit enum variants and references to
earlier copyable scalar inputs. General default expressions and optional
trait parameters remain open. Explicit named arguments can supply implicit
parameters, including comptime inputs. Implicit provider lookup is pending.

A runtime function or inherent method can receive integer, bool and str
comptime parameters from literals or earlier comptime inputs. Each reachable
combination of values has one specialization, including recursive calls.
LLVM signatures contain the remaining runtime inputs in declaration order.
The FL3 argument digest includes the canonical comptime values. General
comptime expression evaluation remains open.

Functions and inherent methods support type, integer, boolean and string clauses. Free functions accept
explicit positional and named types, and calls can infer inputs from
argument types, including nested records, pointers and optionals. Open
bodies are checked with rigid variables. Concrete instances are checked
again with substituted parameters and local annotations before lowering.
Value inputs can be inferred from nominal arguments and forwarded into
other clauses or comptime parameters. Their declared domains determine
the runtime literal types. FL3 symbols use the mathematical values.
Only closed layouts reach LLVM. Clause defaults, general constraints,
generic generated methods and result-directed inference remain open.

Runtime function values support positional inputs, including generic
callback signatures, and value or void results. Taking a function address
keeps its definition reachable. Indirect calls use LLVM fastcc after
checking arity and types. An open `%c fn` qualifier retains its
`c: Type.vars.Closure` parameter through inference and forwarding.
Ordinary functions supply the empty environment, which disappears
from the runtime signature but remains a comptime specialization input.
Nonempty captures and taking addresses of functions
with open clauses, defaults or explicit return views remain open.

Unsafe calls require an unsafe function or a lexical unsafe block. Function
types preserve this requirement through indirect calls and trait matching.
Safe functions can supply unsafe callbacks. Block exit restores the outer
safety context. The bootstrap still applies its ordinary move and view
checks inside unsafe blocks.
Unsafe traits require an explicit `unsafe impl` or `unsafe derive` for
each implementation. The marker does not change method call safety or
provide an unsafe context inside a method.

Conditional outcomes can select ordered cases on boolean parameters
and integer comparisons. Specification field reads are compared with
entry loads before possible mutation, including immutable local aliases.
The verifier follows the feasible control-flow edges for each entry
condition, checks direct and transitive effects, and publishes the union
to callers. Conditional trait guarantees are not supported yet.

Explicit outcomes can bound access to pointer parameters, quoted pointers,
nested fields and the constant, heap, local, global, TLS and external
roots with read, write, modify and kill. The external root covers the
same accesses on parameters and other roots. System effects require a
separate grant.

The compiler indexes the memory effect bindings, specification functions
and public re-exports from the builtin package in the selected sysroot.
Qualified calls, imports and prelude references resolve after module binding.
The supported operations have zero inputs or forward a variadic view pack
to primitives and conjunctions. This is a partial index of builtin.
General specification evaluation and the full builtin package remain open.

The checker tracks dereferences and propagates call effects to argument
roots until recursive summaries stabilize. Each open quote has a distinct
logical input even when a concrete global needs no ABI slot. A local
specification can combine receiver storage with a trait view of a
pointer quote, such as `union_view(self, T.region(p))`. The bound on
`T` selects the trait unless explicitly qualified. The authorization
follows the identity of `p` through specialization. Quoted return views
and global quotes in these composite views remain open. Public calls use signature
bounds. Private calls use inferred effects. Unproven external reads and
unknown callback effects fail explicit bounds. Pointer stores check the selected field and require write access.
Nullary specification methods distinguish value and pointer receivers,
including in trait contracts. A value receiver can expose a field's
storage with `self.field'cell`. A nested specification can use a pointer
field as the receiver of another view. Slot access does not prove the
origin of a loaded pointer. A specification can match an enum receiver
with exhaustive positional patterns and select a projected payload view
or an empty view. Each branch contributes its own path, including the
variant and any payload field. A match is checked even if unused.
Inherent specification methods with pointer receivers can read fields
with a declared result type, including an implementation parameter.
These observations are available to case predicates and index expressions.
Runtime calls are rejected. General AsCell adaptation remains open.

Pointer-receiver views can bind usize parameters in a refcell index
or half-open range. A caller can supply literals and usize parameters.
The compiler remaps indices through calls, including reordered arguments.
Unresolved actuals widen the inferred path to the enclosing allocation.
Only constant intervals and identical symbolic bounds prove coverage.

Nullary inherent spec methods returning MemoryView may project fields
of a pointer receiver in the same module. They are checked separately
from runtime code and contribute no LLVM functions. Traits can require
such a method or default to the receiver. Qualified outcomes such as
`read(A.as(State).region(p))` check the receiver and trait bound. Open
and cross-module selections retain a symbolic view. Specialization
resolves local implementations again before checking field accesses.
A local specification may also select a qualified trait view on a
receiver field, for example `T.as(State).region(self.inner)`. The field
path prefixes every path returned by the selected implementation.
Trait methods can declare bounds on whole pointer parameters, heap
and system effects. Implementations must satisfy those bounds even
when they rename parameters. Calls through a type variable use the
trait declaration. A bound like `read(Self.region(self))` retains its
view through a generic call. For local implementations it expands to
the selected fields, including unions and empty views. A local pointer
specification such as `spec fn first(p: *Pair) -> &p *i32 { p.left }`
can supply a projected address to a receiver view. Direct projections
support explicit and inferred type arguments. A pointer result can supply
a view through AsCell or an explicit refcell. A runtime helper contributes
only its declared return root and a spec helper cannot run at runtime.
Loaded addresses still need independent storage provenance. Indexed regions,
cleanup and quoted inputs in trait method outcomes remain open.

Runtime pure functions check direct callees transitively, including
recursive calls, and distinguish local addresses from external reads.
Indirect calls in pure bodies require a pure function type. A pure
function can supply an ordinary callback with an identical signature.
The analysis conservatively rejects pointer-valued loads and lacks
closure environments and value-receiver contracts.

It supports forward calls, UTF-8 string literals, parentheses,
addition, subtraction, multiplication,
expression bodies, sequential let and var bindings, reassignment, boolean
locals, comparisons, short-circuit logic, while loops, conditional expressions
with scoped bindings, guarded return, break and continue statements, and a
tail expression or explicit return. The check command resolves bodies
without loading LLVM. Object emission requires a zero-argument main returning i32 or void.
Void functions can omit the result annotation. Calls can be statements,
and conditional statements can omit else. The C wrapper returns zero
when main returns void.
Internal functions use fastcc and FL3 symbols for versioned and unversioned root
packages with fixed scalar signatures. Source diagnostics include filenames, lines, Unicode columns and byte offsets. The full type and resource system, other CLI modes and compiling
this package with its own output remain open.

The evaluated `^attrs.abi(.c)` attribute selects C imports, exports
and callback conventions. Function pointer types retain the convention
and safety qualifier. Indirect calls use the same scalar and record ABI
as direct calls. The comparison suite exchanges pointers with C in both
directions, including a callback that takes and returns a padded record.
On Linux x86-64, a marked record of integers, pointers and nested marked
records can cross by value when its size is 1, 2, 4 or 8 bytes. The backend
checks field-based size and alignment against LLVM target data, then packs
or unpacks one integer register at the C boundary. Internal calls retain
record types. Larger records can be passed by pointer. Multiple register
classes, indirect aggregate returns and floating-point fields remain open.

Executable builds and runs pass the native object to `LUNA_CC` (default
`cc`) for linking. A private directory under the system temporary directory
holds the intermediate object and the executable for `run`. Its owner removes
these files on success and on linker failure.


Package directories accept a package.fl constant object with string and
boolean fields, constant references and an explicit entry or src defaults.
Package builds emit executables. Path dependencies accept package aliases,
namespaces and version requirements. Package directory identities deduplicate
shared dependencies and cycles are rejected. Explicit std resolves against
--sysroot, LUNA_SYSROOT or library in the current directory. Compiling std
still requires additional language support. Symlink entries, workspace
inheritance and feature selection remain unsupported.

For manifest-free source trees pass the root main.fl or lib.fl. Discovery
includes siblings, directory modules and their mod.fl bodies. Explicit use
paths, groups, aliases and re-exports resolve to their original declaration.
All modules are checked, then native emission follows calls from main.
Wildcard imports deduplicate declaration identities and defer ambiguity to
use sites. Leading dots select parent scopes. Inline modules share source
positions with their defining file. An explicit `pub mod name;` exports
a discovered child. Duplicate and missing modules are rejected.

Ordinary enums support unit variants and positional payloads, including
generic fields. Nested groups preserve each leaf’s qualified path. A
whole-group pattern covers its descendant leaves without binding payloads.
Group names cannot be constructed. Single variants use the payload representation directly.
Multi-variant values use 8, 16 or 32 bit tags and aligned payload storage.
Match arms support positional bindings, ignored fields and a final wildcard.
Inspecting a tag leaves its place available. Binding an affine payload
consumes the subject. Checking follows moves through branches, loops and
reassignment. Named payloads, custom encodings, derived Copy, general
patterns and full resource analysis remain open.

Transparent type aliases can name primitive, wrapped and nominal types.
Alias applications resolve in their declaration module and share the
positional and named parameter binder with structures and enums. The
underlying type determines the layout and FL3 identity. Alias dependency
cycles are diagnosed even for unused generic aliases.

Ordinary structures support named initializers evaluated in declaration
order, nested by-value layouts, field projections and partial moves.
Layout dependencies are resolved after imports. Defaults, field assignment,
and custom layouts remain open. Generic structures and enums accept
positional and named types, booleans and integer literals in declared
domains through 64 bits. Closed instances check trait bounds after
implementation registration, including fields and aliases. Defaults resolve in the declaration module and
can reference earlier parameters. Nested applications substitute these values into field types.
The normal-form identity and FL3 symbols include the values even when the
physical layout is unchanged. Inferred arguments, dependent
domains and general comptime expressions remain open.

Optional values retain each layer of presence and absence in their types,
FL3 terms and layout. Supported operations include contextual injection,
null, payload and null match arms, let-else binding and propagation to
optional function results. Pointer niches and full patterns are still open.

Inherent implementations on nominal types support Self,
associated functions, value and pointer receivers and method calls.
Generic implementations match the receiver or explicit nominal type
against the declared pattern. Type and value parameters substitute into
the subject, method signatures and bodies. FL3 records the open
implementation header separately from the concrete arguments.

Runtime pointers support address formation, field addresses, explicit Copy
reads and statement assignments through `p.*` for independent Copy
values. A plain assignment evaluates the address once without loading
the old value. Constant storage cannot be a write target.
Direct loans prevent conflicting moves and overwrites through argument
evaluation and local binding scopes. Pointer results propagate parameter dependencies
through calls and recursive groups. Return views can name several inputs or
nested record fields, for example `&a &b` and `&pair.left.x &pair.right`.
Public functions must cover every returned parameter dependency with
the declared view. Private calls infer paths from the body. Branches keep
distinct field paths. Mutable loads and recursive paths may widen to
a common prefix or the entire parameter. Returning a local address is rejected. Storage and
aggregate dependencies are conservative. Full view expressions, stores of pointer-bearing values and general
dependent views remain open.

Generic methods introduce a second set of inputs after those of the
implementation. Trait checks compare rebased method parameters, including
their domains and requirements. Receiver calls infer method inputs in
concrete bodies and through generic trait bounds.

Runtime traits support required methods on concrete and generic nominal
subjects. Evidence lookup checks bounds recursively on matched arguments.
Within an interface the most structurally precise applicable implementation
wins. Equal-depth overlapping heads conflict, including repeated variables.
The compiler checks ownership, overlap, receiver, parameters, result and
return view before checking bodies. Trait identity contributes to the
method symbol. Same-priority trait candidates are ambiguous under
[member projection](../../docs/type/member-projection.md). Use
`value.as(Trait).method()` to select a particular source. Function bounds support
`where T :- First + Second` and `where T, requires T :- First`. The
open body checks receiver calls against the required signature and
records the selected interface. Specialization keeps that source even
when the concrete type has an inherent method of the same name. Calls
must establish every bound, including markers and forwarded bounds.

Associated types support required declarations, defaults and explicit
equations in nominal implementations. The compiler checks missing and
cyclic equations and resolves `Self.Item` relative to the declaring trait.
A bounded `T.Item` retains the selected member until substitution.
A constraint such as `requires T.Item :- Read` supplies methods on that
projection only. Forwarding and concrete calls must prove the constraint.
Supertrait bounds expose transitive members and require independent
implementation evidence for each parent. Multiple paths to the same
declaration count once. Distinct inherited methods require disambiguation.
Default method bodies are checked against the trait and inherited
requirements even when every implementation overrides the method.
An omitted method specializes the trait body on Self and the method
arguments. Its dispatch contributes to the caller’s FL3 symbol.
General associated values and parameterized traits remain open.

Function and method declarations retain their evaluated attribute objects
by defining module and source position. Boolean experimental and stable
markers are metadata and do not change the native calling convention.

The bootstrap CLI loads the attrs package from the selected sysroot,
including its bindings, constructors, exports and prelude. Its prelude is
omitted for the provider itself and packages with implicit_prelude disabled.
The evaluator handles object constants and a subset of pure comptime
functions with scalar arguments, local bindings and optional matches.
It resolves the evaluated boolean keys for intrinsic enums and default
derivation strategies. Target intrinsic execution, general comptime
expressions and other official attribute consumers remain open.

Concrete runtime traits can use parameterless method-generating strategies.
An explicit `.use(strategy)` selects the strategy by declaration identity.
Otherwise exactly one visible strategy marked `^attrs.derivation.default`
must match. Each trait in a multi-target request produces a separate
implementation. Generated bodies use the strategy's lexical scope and
the application’s Self. Calls use the specialized FL3 method symbols.
Strategy inputs, constraints, reflection and compile-time generation of
method bodies remain open. In particular, parsing a request for Clone
or Copy does not implement the standard library's derivation strategies.

Closed error rows support success injection, explicit error
construction, postfix propagation and wildcard recovery. The native result
holds an error tag and an aligned union of the possible payloads. Target
ABI queries determine storage size and alignment. Each propagated
member is mapped to its destination tag by type. Empty rows reduce to
the success type. Typed recovery arms, catch and open rows remain open.

Named and anonymous test bodies are checked in their defining module.
Labels do not introduce callable names. Ordinary builds omit test roots.
A test runner for the bootstrap CLI remains open.

An operation request may supply an immediate total handler. Payloads
are evaluated once before binding the arm. The operation declaration
determines the payload and response types, including inferred type
arguments. A singleton direct row can also be forwarded across calls.
The fastcc function receives a callback pointer and an environment
pointer. Operations call the callback using the C convention, then
check the direct abort flag before continuing. A handler can return a
non-pointer value from the enclosing function across these calls.
Grouped operations retain the declaring effect group in their FL3
identity. A direct row can name one member or a singleton group. Async
declarations retain their own mode and signature. Async task delivery
and awaiting responses remain open.
The slot identity includes the operation's applied arguments. Ordinary
lifted handlers have FL3 helper symbols. Inline operations use private
callbacks when passed across calls.

Multiple operations in a row, lexical captures in lifted handlers,
nested nonlocal exits, direct passing and continuations remain open.

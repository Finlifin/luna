# llvm_kit

An LLVM-C backend for typed functions with control flow. `Llvm.system_library()`
uses the trusted Linux loader search path for `libLLVM.so`. This package was
exercised on x86-64 Linux with LLVM 23.1.5. A caller can also open a trusted
versioned library with `dynlib.Library.open` and pass it to `Llvm.load`.
The shared library must implement the LLVM-C signatures and x86 registration
symbols declared in `src/bindings.fl`. Only the load boundary and raw calls
require the caller to assert ABI compatibility. The other packages do not
link LLVM.

The library outlives the borrowed dispatch table. Contexts own types and
outlive their modules. Functions, blocks and values borrow their module.
Builders, printed messages, target machines and output buffers have their own
disposers. Keep operations on the same context serialized. Do not alter raw
handles or mutate the module through foreign calls while using safe wrappers.

`Context.integer` supports LLVM integer widths from 1 to 8,388,608 bits.
`Function.constant_words` takes exactly the number of 64-bit limbs required by
the type, least significant first, and rejects stray high bits.
`Context.floating` supports half, bfloat, single and double precision.
`Context.pointer`, `Context.structure` and `Context.packed_structure` create
opaque pointers, ordinary literal structures and packed literal structures.
`Function.global_bytes` copies UTF-8 bytes including embedded zeros into a
private constant and appends a terminator. `Module.global_constant` gives a
same-module constant initializer distinct, address-significant storage.
`Module.global_variable` uses the same initializer checks for writable storage.
An explicit `.symbol` selects weak ODR linkage. All definitions with that
name must agree across modules. The default linkage is private.
Use `Function.global_address` in each function that refers to that global.
`Function.constant_struct` groups
constants. `Builder.aggregate` validates all runtime fields before emitting
insertions in layout order. `Builder.extract` checks the structure and field index.
`Function.constant` now returns `!LlvmErr Value` because the function result
can be noninteger. `Module.function` accepts
parameters with a common result and argument type. `Module.declare` accepts
a slice of individual parameter types and a separate result type. `Function.entry` reopens
the same block. `Builder` checks both operands against the current module and
function before issuing an arithmetic instruction. The returned `Value` borrows
the same module as the left operand. It survives dropping the builder, so the
caller can resume the function with a new builder as in the example. A return
closes the block for all builders.

`Builder.integer_cast(value, target, signed)` checks both integer types and
their owners. The source signedness selects sign or zero extension. Narrowing
preserves the low bits. Equal widths preserve the bit pattern.

`Builder.arithmetic` and `Builder.cast` check lane types and widths, including
fixed SIMD vectors. `Builder.switch` requires unique integer constants and
one destination per case. Use `Builder.phi` for a multi-way merge.
`Builder.call` accepts a function
from the same module and a slice of caller values matching the callee's
arity and per-parameter LLVM types. The result belongs to the caller and retains
the callee's return type. Arithmetic and returns check types separately.
`Module.function` defaults to the C calling convention. Pass `.convention = .fast`
to select LLVM fastcc for the declaration and every direct call.
Verification reports malformed IR through `LlvmErr`.
`TargetMachine.host` registers the native target. `emit` verifies and clones
the module before code generation. `ObjectEmitter.bytes()` borrows the native
object buffer. `write(path)` persists it. `Context.parse_ir` accepts LLVM IR
from a trusted producer. `TargetMachine.configure` applies the machine's
triple and layout. `TargetMachine.optimize` runs a PassBuilder pipeline,
such as `default<O2>`, after verifying the module. This invalidates all
earlier views of the module's functions, blocks, instructions and globals.
`Module.bitcode` and `TargetMachine.assembly` return independently owned
buffers with the same interface as object output.

`Module.link_ir(text)` merges a second trusted IR module in the same context.
Call it after target configuration and before creating debug metadata or
running passes. An omitted triple or layout inherits its counterpart's value.
Explicit target conflicts return `LlvmErr.Target`. Parsing, verification or
link failures return `LlvmErr.Malformed` and preserve the original module.
Linking invalidates earlier views of the module, just like optimization.

For ThinLTO, run the requested `thinlto-pre-link` pipeline, then call
`Module.thin_bitcode`. The ordinary LLVM-C bitcode writer omits the global
summary index. This method pipes the bitcode through `opt -module-summary
-module-hash` and checks both records with `llvm-bcanalyzer`. Both tools
must match the loaded LLVM release. The method returns an error on a
version mismatch, a failed tool, or a missing record.

`TargetMachine.create` accepts `TargetOptions` for the triple, CPU, features,
optimization level, relocation mode and code model. An empty triple selects
the host. The x86 family, ARM, AArch64, RISC-V and WebAssembly require their
corresponding target registration symbols in the loaded LLVM library.

`Module.debug_info` opens a scoped DIBuilder session. Choose `.lines` for
line tables or `.full` for subprograms with basic scalar type information.
Call `annotate(symbol, line)` for known function locations, then
`annotate_all()` to mark the remaining definitions with unknown line zero.
End the session before verification, optimization and emission. Its destructor
finalizes and releases the DIBuilder.

`Function.attribute` attaches a verified property to a generated function.
`Function.parameter_attribute` uses zero-based argument indices and checks
pointer types, alignment and the context of typed `sret` and `byval` payloads.
Only the producer can prove the semantic promises made by these attributes.
Use `symbol` and `section` on globals and functions to choose linkage,
visibility and target section. `Global.thread_local_model` selects TLS.

`Module.intrinsic` looks up the requested overload in the active LLVM
library. Use `Builder.call` with the returned function for math, bit counts
and checked arithmetic. `Builder.inline_asm` and `inline_asm_void` are unsafe.
The caller must supply valid instructions, constraints and target clobbers.

## Native example

The [Flurry program](examples/emit/src/main.fl) generates `weighted(x, y) = 3*x + y`.
From the repository root with Linux, LLVM and Clang installed, run

```sh
mkdir -p target
luna test packages/llvm_kit --sysroot library
luna run packages/llvm_kit/examples/emit --sysroot library
cat target/weighted.ll
llvm-readobj --file-headers --symbols target/weighted.o
clang packages/llvm_kit/examples/emit/caller.c target/weighted.o -o target/weighted-test
./target/weighted-test
```

The C caller checks positive and negative arguments. The rejection fixture
`luna check packages/llvm_kit/tests/escape_context --sysroot library`
should report E7306 twice, once for a module escaping a local context and
once for an instruction escaping a local module despite a live context.

## Attribution & References

- Dynamically binds to the **LLVM-C API** (`libLLVM`) from **The LLVM Project** (<https://llvm.org/>). LLVM is licensed under **`Apache-2.0 WITH LLVM-exception`**; `llvm_kit` itself is a clean-room Flurry wrapper under this repository's MPL-2.0 license and loads the user's system `libLLVM` at runtime.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.

## Control flow

`Function.block()` appends a successor, reserving the entry block first.
Use `Builder.compare` with an `IntPredicate` to produce an i1 for
`cond_branch`. Both branch destinations must belong to the current function.
A branch closes its source block for all builders. Place `phi_pair` before
non-PHI instructions at a two-way join. The builder checks operand types and
owners. Module verification checks predecessor coverage and dominance.

`Function.stack_slot` allocates in the entry block before it is terminated.
The slot tracks its element type and function independently of SSA values.
`Builder.store` checks that type and `Builder.load` supplies it to LLVM.
The caller must initialize the slot on every path reaching a load.

`load_with` and `store_with` accept an `Access` for explicit alignment,
volatile access and atomic ordering. A zero alignment keeps the target
default. `cmpxchg` checks success and failure orderings before it emits
the pair of original value and success flag. `gep` advances a slot by its
element stride. With `.element = true` it indexes an array slot. Use
`copy_bytes` with `.overlap = true` for a move between overlapping ranges.

`StackSlot.address` obtains the SSA pointer to a local. Given a checked
structure slot, `Builder.field_address` derives a field slot with its actual
LLVM element type. `Builder.indirect` requires unsafe because opaque pointer
types alone cannot establish the pointee type, lifetime or access rights
of generated code. The producer must establish those before emitting loads
or stores.

Use `Module.procedure`, `Builder.call_void` and `Builder.ret_void` for
functions without a result. The builder checks the signature before it
emits a call or return. A void call produces no SSA value.

`Context.array` creates a fixed-length LLVM array. `TargetMachine.layout`
reports the ABI allocation size and alignment in bytes for a sized type
using the same target data as native object emission.

`Function.make_private()` keeps a generated definition local to its module.
`Function.function_address` takes a same-module function address for use
in the caller. Unsafe `Builder.call_indirect` and `call_indirect_void`
check pointer kind and operand ownership. The caller must ensure the
target is live and matches the supplied convention, argument types and
result, since LLVM opaque pointers do not carry these details.

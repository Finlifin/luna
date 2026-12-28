# Safety Tiers

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-verification/safety.md)

Systems programming demands both strong compile-time safety guarantees and exact low-level hardware control. A rigid binary choice—either restricting the entire codebase to a single safe subset or abandoning static enforcement everywhere—cannot simultaneously satisfy high-reliability application logic and kernel or driver internals. Flurry resolves this tension by providing **three explicit safety tiers** for functions and code blocks (`safe`, `unsafe`, and `verified`), each with well-defined static checking strength, clear boundary rules, and seamless coexistence inside a single codebase.

| Safety Tier | Keyword | Static Checking Carrier | Primary Guarantees | Typical Use Cases |
| --- | --- | --- | --- | --- |
| **`safe`** (default) | *(none)* | Normalized IR | Affine ownership (`Once`), pointer reachability, explicit algebraic effect checking, contract-checked calls | Everyday application logic, standard libraries, parsers, compiler passes |
| **`unsafe`** | `unsafe` | Explicit opt-out boundary | Programmer-maintained invariants; audited opt-in gates (`unsafe { ... }`, `unsafe impl`) | Syscalls, drivers, FFI, allocators, lock-free containers, low-level hot loops |
| **`verified`** | `verified` | Concrete host pipeline IIR | Full OSL + SMT behavioral and heap proofs (`requires`/`ensures`/`outcomes`/`invariant`/`decreases`) | Cryptography, kernel critical paths, allocator proofs, financial state machines |

---

## `safe` (Default)

Functions and blocks written without a safety modifier belong to the `safe` tier. It is the default tier for everyday application, library, and compiler development.

`safe` code enforces the following static guarantees:

- **Affine types (`Once`)**: Grounded in linear logic, affine ownership prevents resource leaks and double-frees by ensuring that every non-`Copy` value is consumed at most once. Observations that satisfy memory-view contracts may repeat safely, while deterministic cleanup fulfills all remaining drop obligations on every exit path.
- **Reachability analysis**: Pointers and borrowed views may be dereferenced only while their target storage remains live and reachable, ruling out dangling pointers and use-after-free bugs.
- **Side-effect tracking**: The algebraic effect system makes computational effects explicit in function signatures, and the compiler statically verifies effect propagation and handling.
- **Checking carrier**: Every `safe` obligation is verified on **normalized IR**, covering implicit drop/cleanup paths as well as call-site and callee memory contracts.

```flurry
fn process(data: *Config) -> String {
    data.name.clone()
}
```

In this `safe` function, the compiler statically checks that `data` is readable for the duration of the call, that `data.name.clone()` respects its memory-effect and allocator contracts, and that the returned `String` transfers clean ownership to the caller.

```flurry
-- Rejected in `safe`: consuming an affine (non-Copy) handle twice
fn double_close(handle: FileHandle) {
    close_file(handle);
    -- Compile error: `handle` has already been moved
    close_file(handle);
}
```

---

## `unsafe`

Annotating a function or block with `unsafe` explicitly opts out of specific compiler-enforced static checks so low-level operations can be expressed directly:

```flurry
unsafe fn raw_memcpy(dst: *u8, src: *u8, len: usize) {
    -- Pointer arithmetic, unchecked memory copies, and other low-level operations
}

fn safe_wrapper(dst: *u8, src: *u8, len: usize) {
    -- Calling an unsafe function requires an explicit unsafe block
    unsafe {
        raw_memcpy(dst, src, len);
    }
}
```

### Appropriate Uses of `unsafe`

- System calls, memory-mapped I/O, and hardware driver interfaces
- Foreign Function Interface (FFI) boundaries with C or platform ABIs
- Low-level data structure internals (for example, slab allocators or lock-free concurrent containers)
- Tight, performance-critical internal kernels where bounds or layout invariants are upheld manually

### Core Discipline

**`unsafe` does not mean "no rules."** Opting out of automatic enforcement shifts responsibility from the compiler to the author: developers must manually uphold every memory, aliasing, alignment, and lifetime invariant at the `unsafe` boundary and document those invariants clearly for auditors and callers. When stronger assurance is required, the `verified` tier provides a formal path to prove and deliver those same invariants.

### `unsafe trait` Boundaries

Interfaces can also delegate invariants to implementers rather than callers. An [`unsafe trait`](../traits/declarations.md#implementer-assumed-invariants) declares obligations that the compiler cannot verify from method signatures alone; implementers explicitly assume those obligations by writing `unsafe impl` or `unsafe derive`. Declaring an `unsafe impl` does **not** turn its method bodies into implicit `unsafe` blocks—any unsafe operation inside a method body still requires an explicit `unsafe { ... }` block or `unsafe fn` modifier.

```flurry
pub unsafe trait AlignedBlock {
    fn base_addr(*self) -> usize;
    fn alignment(*self) -> usize;
}

pub struct PageBuffer {
    addr: usize,
}

-- Implementer explicitly assumes the alignment invariant via `unsafe impl`
unsafe impl AlignedBlock for PageBuffer {
    fn base_addr(*self) -> usize {
        self.addr.*
    }

    fn alignment(*self) -> usize {
        4096usize
    }
}
```

### Additional Language and Standard Library `unsafe` Gates

Beyond direct raw pointer manipulation, FFI calls, and `unsafe fn` invocations, Flurry protects two critical hardware and runtime boundaries with `unsafe` gates:

- **Target ISA feature attributes (`^attrs.compilation.target_feature`, DR-0017)**:
  - A function annotated with ISA features beyond the compilation target's baseline may itself be declared as a safe `fn`.
  - However, any call site whose static feature set does not satisfy `callee.features ⊆ caller.features ∪ target.baseline_features` **must** be wrapped in an `unsafe { ... }` block, placing runtime CPU feature-detection responsibility squarely on the caller.
  - Functions carrying extra target features cannot be safely coerced to ordinary safe function pointers, cannot be combined with `^attrs.compilation.inline_always`, and have their feature names validated at compile time against the target architecture's whitelist.

  ```flurry
  ^attrs.compilation.target_feature("avx2")
  fn dot_product_avx2(a: Slice<f32>, b: Slice<f32>) -> f32 {
      -- Uses AVX2 vector operations directly
      ...
  }

  fn dot_product(a: Slice<f32>, b: Slice<f32>) -> f32 {
      if cpu_supports_avx2() {
          -- Caller accepts hardware-capability responsibility at this boundary
          unsafe { dot_product_avx2(a, b) }
      } else {
          dot_product_scalar(a, b)
      }
  }
  ```

- **Explicit stack pool contracts (`std.runtime.StackPool`, DR-0018)**:
  - `std.runtime.StackPool` is a `pub unsafe trait`. Implementers must guarantee that `acquire_stack(*self, min_bytes) -> &self !StackPoolErr StackSlot` returns an exclusive, properly aligned, live execution stack equipped with either hardware overflow protection or proven stack bounds.
  - The `&self` reachability annotation statically prevents any acquired `StackSlot` or escaping continuation from outliving the pool that owns its backing memory.
  - Until backend machine-level stack-bound proofs are available, the unguarded `BoundedStackPool` must be constructed through an `unsafe fn`. Conversely, `GuardedStackPool` must return `StackPoolErr.GuardPageSetupFailed` whenever it cannot install a hardware `PROT_NONE` guard page—it must **never** silently degrade to unguarded heap memory.

  ```flurry
  -- GuardedStackPool fails explicitly rather than degrading silently
  fn init_guarded_pool(slot_bytes: usize) -> !StackPoolErr GuardedStackPool {
      GuardedStackPool.new(slot_bytes)!
  }
  ```

---

## `verified`

Annotating a function with `verified` requires the compiler to formally verify the function's behavior against an explicit logical specification:

```flurry
verified fn checked_increment(value: u32) -> result: u32
where
    requires:no_overflow value < 4294967295u32,
    ensures:incremented result == value + 1,
{
    value + 1
}
```

### Specification and Proof Mechanics

- **Surface specification clauses**: `verified` functions state behavioral and memory contracts using `requires` (preconditions), `ensures` (postconditions), `outcomes` (multi-exit guarantees), `invariant` (loop invariants), and `decreases` (termination measures), alongside body-level `asserts` statements and `'unfold` / `'fold` view hints. Every clause and verification statement supports an optional `:label` suffix for precise failure diagnostics.
- **Checking carrier (Host Pipeline IIR)**: Implementation proofs are discharged on concrete **host pipeline IIR** instances once comptime evaluation, generics, and target layout are resolved. Generic `verified fn` definitions are checked at their concrete instantiations, with library authors writing test cases to drive verification of key concrete instances.
- **Contract enforcement and delivery gate**: Callers verify entry preconditions and rely on declared postconditions for downstream reasoning. If any required implementation proof in a program's dependency closure fails, the compiler refuses to deliver the resulting program artifact.
- **Formal foundation and effect boundary**: `verified` is grounded in **Outcome Logic + Separation Logic (OSL)**. For algebraic effects, `verified` supports **direct-passing** effects only; interaction with non-direct-passing (general resumable delimited continuation) effects crosses an explicit `assumes` boundary checked by gradual / runtime verification.
- **Target domains and roadmap**: `verified` targets high-assurance core components such as cryptographic primitives, kernel critical paths, allocator internals, and financial state machines. Full general program verification, gradual verification, and Structural Program Observation (SPO) are scheduled post-self-hosting; see [Program Verification and Structural Program Observation Vision](design-vision.md) and [Lean Semantics and OSL Verification Design](lean-osl.md).

Calling a `verified` function from `safe` code does not change the `safe` caller's checking carrier (which remains normalized IR). For details on how call contracts and proof dependencies hand off across tiers, see [Contracts, Derivation, and Verification](../resource-management/contracts-and-verification.md).

---

## Cross-Tier Call Rules

The following matrix defines what each safety tier must satisfy when calling a function in another tier:

| Caller → Callee | `safe` | `unsafe` | `verified` |
| --- | --- | --- | --- |
| **`safe`** | Allowed directly | Requires an `unsafe { ... }` block | Allowed directly (caller discharges entry contract and inherits proof dependency) |
| **`unsafe`** | Allowed directly | Allowed directly | Allowed directly |
| **`verified`** | Allowed directly (must prove call satisfies callee preconditions) | Requires an `unsafe { ... }` block and proof of boundary invariants | Allowed directly |

### Practical Consequences of the Call Matrix

- **Containing `unsafe` inside safe abstractions**: A `safe` wrapper validates inputs, establishes invariants, invokes the `unsafe` primitive inside a narrow `unsafe { ... }` block, and exposes a clean `safe` API to the rest of the codebase.
- **Upgrading `unsafe` to `verified`**: A `verified` function may encapsulate `unsafe` low-level operations inside an `unsafe { ... }` block while proving that its declared `requires`/`ensures`/`outcomes` specification holds—turning manually audited invariants into machine-checked contracts.
- **No silent proof bypass**: A `safe` caller invoking a `verified` function cannot ship a binary if the callee's implementation proof fails; the dependency closure preserves proof integrity across tier boundaries.

```flurry
-- Rejected: calling an `unsafe fn` directly from `safe` code without an `unsafe` block
fn missing_unsafe_gate(dst: *u8, src: *u8, len: usize) {
    -- Compile error: call to `unsafe fn raw_memcpy` requires an `unsafe` block
    raw_memcpy(dst, src, len);
}

-- Rejected: coercing a target-feature-gated function into an ordinary safe fn pointer
fn bad_fn_ptr_coercion() -> fn(Slice<f32>, Slice<f32>) -> f32 {
    -- Compile error (DR-0017): cannot safely coerce target_feature function
    dot_product_avx2
}
```

---

## Safety Philosophy

Flurry's three-tier model reflects three guiding engineering principles:

1. **Layered control**: Different components require different levels of static assurance. A uniform "everything safe" rule cannot express hardware and allocator primitives, while an unchecked "anything goes" model sacrifices large-scale engineering reliability.
2. **Explicit boundaries**: `unsafe` must always be marked explicitly and can never propagate silently across functions or blocks. This gives code review, security audits, and tooling exact, localized boundaries to inspect.
3. **Verifiable `unsafe`**: The `verified` tier provides a direct path for bringing low-level `unsafe` implementations under formal guarantees, making "write working `unsafe` internals first, then formally verify them" a practical systems-engineering workflow.

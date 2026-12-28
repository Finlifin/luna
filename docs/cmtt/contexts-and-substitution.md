# Contexts, Binding Identity, and Substitution

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/contexts-and-substitution.md)

## Introduction

An open piece of quoted code cannot run in isolation: it depends on a set of runtime bindings supplied by its enclosing program. In Contextual Modal Type Theory (CMTT), **substitution** connects those declared interface ports to concrete runtime objects available at the splice site while simultaneously updating both the quoted body and any dependent types that mention those bindings.

Flurry provides two complementary mechanisms for wiring contexts:

- **Default correspondence** lets a template body or lexically captured quote refer directly to names already established in its interface without repeating boilerplate mappings.
- **Explicit substitution** (`'[port = src](...)` and `~[port = target]<code>`) exposes ports, renames bindings, redirects inputs, swaps names simultaneously, and disambiguates shadowed scopes.

## Grammar

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
contextual_pattern_type -> < expr -| runtime_binding* >
quote_expr -> '(expr) | '[ substitution* ] (expr)
quote_pattern -> '<pattern> | '[ substitution* ] <pattern>
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
substitution -> id = id
runtime_binding -> id : expr
```

Substitution entries inside `[ ... ]` are comma-separated. Every entry has the strict form `id = id`: both the interface port on the left and the binding target on the right are plain identifiers.

## Formal Specification

### Ordered Dependent Contexts (`Ψ`)

A runtime context `Ψ` is an **ordered sequence** of runtime bindings `x_1: T_1, x_2: T_2, ...`, not an unordered error row (`!E`) or algebraic effect row (`#Eff`):

- **Left-to-right dependency**: A later binding's type `T_k` may depend on the runtime identity carried by an earlier binding `x_j` (`j < k`)—for example, a handle or allocator-indexed container whose type depends on an earlier runtime allocator binding (see [Runtime-Dependent Types](../type/runtime-dependent-type.md)). Carrying a runtime-identity dependency in `Ψ` does **not** grant a compile-time generator permission to read the object's runtime contents.
- **Alpha-equivalence of ports**: Consistently renaming local interface ports throughout `Ψ` and the quoted body preserves the meaning of the contextual interface.
- **Identity is stronger than type or name**: Two distinct external objects that share the same type—or even the same source identifier in different scopes—are **not** the same object. Substitution must preserve every runtime-identity dependency declared in `Ψ`; checking only structural type shape entry by entry is unsound and rejected.

### Substitution Mapping Direction

In every substitution list `[ left = right ]`, the **left-hand side** names the code interface port, and the **right-hand side** names the source or target identifier used at that quotation or splice site:

| Site | Syntax Example | Meaning |
|---|---|---|
| Expression quotation | `'[c = a](a + b)` | Exposes the source binding `a` as open interface port `c` (while `b` keeps its captured identity). |
| Expression splice | `~[c = w]<code>` | Supplies the local runtime binding `w` for interface port `c` of `code`. |
| Pattern quotation | `'[out = inner]<inner>` | Exposes the pattern's internal success binding `inner` under the public output port name `out`. |
| Pattern splice | `~[out = found]<pattern>` | Introduces a fresh runtime binding named `found` when `pattern` matches. |

Normative rules governing substitution lists:

1. **Simultaneous evaluation**: All entries in `[ ... ]` are interpreted simultaneously, never sequentially from left to right. Swapping two names (`~[left = right, right = left]<code>`) exchanges their bindings cleanly without overwriting `left` before reading it for `right`.
2. **Identifiers only on the right-hand side**: The right-hand side of `port = target` must be a plain identifier—never an arbitrary expression with computation or side effects. When an expression must be evaluated first, bind it to an ordinary runtime local (`let tmp = compute();`) and then pass `~[port = tmp]<code>`.
3. **Fresh bindings on pattern splices**: A pattern splice introduces **new** runtime bindings in the success scope; it never assigns into or mutates an existing outer variable that happens to share the same name.
4. **Aliasing vs. merging**:
   - In an **expression splice**, two distinct input ports may be mapped to the same runtime identifier (`~[a = x, b = x]<code>`), after which the expanded runtime program is verified against all real aliasing, read/write, and affine consumption rules.
   - In a **pattern splice**, two distinct output ports must **not** be merged onto the same target identifier without basis; duplicate target names are rejected.

### Default Correspondence and Hygiene

When an explicit substitution entry is omitted for a port, the compiler resolves it strictly through **established binding correspondences**:

1. **Preserved lexical bindings**: Identifiers captured when a quotation is formed retain their original lexical binding identity.
2. **Template-granted interfaces**: Bindings explicitly granted to a template body via a `quote lambda` contextual interface.
3. **Pattern success contexts**: Bindings freshly exported on the success path of a matched pattern or paired `< T -| Ψ >` / `< Ψ |- U >` interface.
4. **`implicit quote` parameters**: Contextual runtime inputs explicitly wired through `implicit quote` parameter declarations.

Hygiene rules for default correspondence:

- **No capture by later shadowing**: Once a binding's identity is fixed in a quotation, declaring a newer local variable with the same name before the splice site never silently redirects the quotation to the newer variable.
- **No type-directed guessing**: Having a local variable in scope with the same type as an open port never authorizes an implicit connection.
- **Explicit disambiguation**: If a required port lacks a valid default correspondence or is ambiguous, the user must supply an explicit `~[port = var]` mapping; the compiler never guesses among identically typed locals.
- **Partial overrides**: An explicit substitution list may override any subset of substitutable open ports while leaving the remaining ports to resolve via their valid default correspondences.
- **Fixed dependencies stay fixed**: A fixed external dependency captured by lexical provenance cannot be converted into a freely substitutable open port merely by renaming or re-annotating the interface.

### Control Boundaries, `unsafe` Propagation (DR-0019), and Resources

Substitution acts uniformly across the entire code witness: the runtime context `Ψ`, the quoted body, the result type, dependent type indices, and the control interface.

#### Closed Control Boundaries

- Control targets for `return`, `break`, and `continue` are never reinterpreted merely because the splice site happens to sit inside a function or loop of the same shape or label.
- Ordinary expression quotations `'(...)` and pattern quotations `'<...>` establish a **closed control boundary**:
  - **Forbidden**: Any `return`, `break`, `continue`, or `resume` that is not closed inside the quotation itself, as well as error (`!`) or optional (`?`) propagation targeting an enclosing function outside the quotation.
  - **Permitted internally**: Functions, closures, and loops declared *inside* the quotation retain their own internal control targets.
  - **Propagated via result type**: Unhandled error rows `!E` and algebraic effect rows `#Eff` must appear explicitly in the quoted result type `R` (e.g., `< Ψ |- !E #Eff R >`) and are verified normally at the splice site.

#### `unsafe` Boundary Inside Quotations (DR-0019)

If a quotation body contains `unsafe { ... }` or any operation requiring an `unsafe` capability, that capability propagates automatically into the contextual code type as `unsafe < Ψ |- R >`:

- Every splice site `~<code_expr>` for an `unsafe < Ψ |- R >` value must itself appear inside an `unsafe` function or an `unsafe { ... }` block.
- A safe `comptime fn` cannot use quotation to smuggle `unsafe` operations silently into a safe runtime function.

#### Resource Semantics Under Substitution

- Copying or aliasing a quoted code value at compile time never duplicates the runtime resources referenced by its body.
- After substitution, every runtime binding supplied to the spliced body undergoes full aliasing, move (`Once`), read/write, reachability, and drop-elaboration checking based on actual post-splice control flow (see [Bindings](../resource-management/bindings.md) and [Drop Elaboration](../resource-management/drop-elaboration.md)).
- The syntactic convenience of default correspondence never relaxes affine ownership or cleanup obligations.

### Interaction Matrix: Ports, Fixed Dependencies, and Substitution Forms

| Binding Origin Inside Quoted Body | Overridable via `~[port = target]`? | Resolved by Default Correspondence? | Behavior Under Outer Shadowing |
|---|---|---|---|
| Explicitly declared port in `< port: T \|- R >` | Yes | Only if valid template/pattern/`implicit quote` correspondence exists | Never captured by an unrelated shadowing local |
| Port exposed via `'[port = src](...)` | Yes | Only if `src` or established correspondence applies | `port` decouples from later shadowing of `src` |
| Unexported lexical capture in `'(a + b)` | **No** (fixed lexical dependency) | Always binds to original captured identity | Unaffected by later `let b = ...;` |
| Internal local declared inside `'(do { let tmp = ...; ... })` | **No** (freshened per splice) | Internal scope only | Freshly allocated per splice; never collides with caller's `tmp` |
| Pattern export in `< T -\| out: U >` | Yes (`~[out = target]<pat>`) | Yes (`~<pat>` introduces fresh `out`) | Always introduces a fresh binding; never assigns to outer `out` |

### Partial Substitution and Disambiguation Rules

When a contextual interface exposes multiple ports—for example `< first: i32, second: i32 |- i32 >`—a splice site may combine explicit overrides with valid default correspondences:

1. Every port explicitly named on the left-hand side of `~[ ... ]` is bound to its named right-hand identifier.
2. Every remaining substitutable port must have a unique, already-established default correspondence (such as an original lexical binding captured at quotation time, a template-granted binding, or a pattern success binding).
3. If an explicit substitution list names the same left-hand port twice (e.g., `~[x = a, x = b]<code>`), compilation fails with a duplicate-port error.
4. If an explicit substitution names a port that does not exist in the code's open interface—or attempts to override a fixed external dependency that was never exposed as a port—compilation fails rather than silently ignoring the entry.
5. In pattern splices `~[left = target, right = target]<pat>`, assigning two distinct pattern exports to the same target identifier is rejected because pattern outputs cannot be silently merged.

### Algebraic Effects and Error Rows Across Substitution

Substitution never erases or alters the effect or error rows of a quoted body:

- If a quoted expression invokes an algebraic effect `log(x)#` inside `'(...)`, its contextual type is `< x: i32 |- #log i32 >` (or `< x: i32 |- #log void >`), and the splice site must either reside in a function declaring `#log` or enclose the splice in a handler `(~[x = v]<code>)# { log(msg) => ... }`.
- Similarly, if a quoted expression may fail with `error DecodeErr.Truncated`, its contextual type carries `!DecodeErr`, and the splice site must either propagate `!DecodeErr` or handle it with `(~[...]<code_expr>)! { ... }`.
- Effect and error rows are checked **after** substitution has instantiated any dependent types mentioned inside the effect or error signatures.

## Common Examples

### Quotation Preserves Original Lexical Binding Identity

Later shadowing does not hijack a binding already captured when the quotation was created:

```flurry
fn read_original(value: i32) -> i32 {
    const code = '(value + 1i32);
    let value = 100i32;
    ~<code>
}

test { println("{}", read_original(41i32)); }
```

Output: `42`. The shadowing `let value = 100i32` creates a distinct binding identity and does not alter the parameter identity recorded inside `code`.

### Exposing a Port at Quote Time and Redirecting at Splice Time

Use `'[port = src](...)` to turn a lexical reference into an explicitly substitutable interface port, while leaving other captured bindings fixed:

```flurry
fn redirected(a: i32, b: i32, replacement: i32) -> i32 {
    const code = '[port = a](a + b);
    ~[port = replacement]<code>
}

test { println("{}", redirected(1i32, 2i32, 40i32)); }
```

Output: `42`. The explicitly opened port `port` is redirected to `replacement` (`40i32`), while `b` (`2i32`) continues to refer to its originally captured parameter binding.

### Simultaneous Port Swapping

All mappings in a substitution list take effect at the same time:

```flurry
fn swapped(left: i32, right: i32) -> i32 {
    const code: < left: i32, right: i32 |- i32 > = '(left - right);
    ~[left = right, right = left]<code>
}

test { println("{}", swapped(3i32, 10i32)); }
```

Output: `7` (`10 - 3`). Because substitution is simultaneous rather than sequential, `left = right` does not overwrite `left` before `right = left` reads it.

### Default Correspondence Granted by a Template

A `template fn` grants an explicit contextual interface to its `quote lambda` body so callers can write clean bodies without manual substitution boilerplate:

```flurry
template fn with_adjusted(
    value: i32,
    quote lambda body: < adjusted: i32 |- i32 >,
) -> i32 {
    let adjusted = value + 1i32;
    ~<body>
}

fn doubled use with_adjusted { adjusted * 2i32 }

test { println("{}", doubled(20i32)); }
```

Output: `42`. Because `with_adjusted` explicitly grants `adjusted: i32` to `body`, the template body and `~<body>` share a valid default correspondence.

### Preserving Dependent Context Order During Substitution

When a later port's type depends on an earlier binding's runtime identity, substitution updates both the binding and the dependent type together:

```flurry
struct Handle where quote owner: lift *u32 {
    tag: u32,
}

fn verify_pair(
    owner: *u32,
    handle: Handle<owner>,
) -> u32 {
    const read_tag: < ctx_owner: *u32, item: Handle<ctx_owner> |- u32 > = '(item.tag);
    ~[ctx_owner = owner, item = handle]<read_tag>
}
```

Substituting `ctx_owner = owner` transforms `Handle<ctx_owner>` into `Handle<owner>`, which matches `handle`'s exact runtime-dependent type. Supplying a `Handle<other_owner>` associated with a different `*u32` would be rejected even though both owners have type `*u32`.

### Rejected: Missing Context Supply

The following standalone example is rejected:

```flurry
fn missing() -> i32 {
    const code: < needed: i32 |- i32 > = '(needed);
    ~<code>
}
```

The virtual port `needed: i32` in the contextual interface does not materialize a runtime value on its own. Because the splice site supplies no binding for `needed`, compilation fails.

### Rejected: Arbitrary Expression on Substitution Right-Hand Side

The following standalone example is rejected:

```flurry
fn bad_rhs(x: i32) -> i32 {
    const code: < port: i32 |- i32 > = '(port * 2i32);
    ~[port = x + 1i32]<code>
}
```

The right-hand side of a substitution entry must be an identifier, not an expression (`x + 1i32`). Bind the expression first (`let next = x + 1i32;`) and then splice with `~[port = next]<code>`.

### Rejected: Splicing `unsafe` Code in a Safe Function (DR-0019)

The following standalone example is rejected:

```flurry
fn safe_entry(ptr: *i32) -> i32 {
    const read_ptr: unsafe < p: *i32 |- i32 > = '(unsafe { p.* });
    ~[p = ptr]<read_ptr>
}
```

Because `read_ptr` carries the `unsafe` capability prefix, splicing it inside `safe_entry` without an enclosing `unsafe { ... }` block or `unsafe fn` declaration is rejected.

### Rejected: Aliasing Two Affine Ports to the Same Resource

Mapping two expression ports to the same runtime identifier is syntactically valid at substitution time, but post-splice affine move checking still enforces `Once`:

```flurry
struct Token { id: u32 }

fn consume(t: Token) -> u32 { t.id }

fn double_move(tok: Token) -> u32 {
    const both: < a: Token, b: Token |- u32 > = '(consume(a) + consume(b));
    ~[a = tok, b = tok]<both>
}
```

Here `Token` is move-by-default (`Once`, not `Copy`). Mapping both `a` and `b` to `tok` produces `consume(tok) + consume(tok)`, which is rejected by post-splice move analysis because `tok` is consumed twice.

### Rejected: Turning a Fixed Lexical Capture into an Open Port by Re-Annotation

```flurry
fn fixed_not_free(a: i32, b: i32) -> i32 {
    const captured = '(a + b);
    const widened: < port: i32 |- i32 > = captured;
    ~[port = b]<widened>
}
```

`captured` bound both `a` and `b` as fixed lexical dependencies rather than exposing `a` via `'[port = a](a + b)`. Re-annotating `captured` cannot disguise a fixed dependency as a freely substitutable port.

### Rejected: Duplicate Pattern Export Targets

```flurry
fn merge_outputs(pair: Tuple<i32, i32>) -> i32 {
    const pat: < Tuple<i32, i32> -| left: i32, right: i32 > = '<(left, right)>;
    let ~[left = same, right = same]<pat> = pair;
    same
}
```

Pattern splices introduce fresh independent bindings for every exported port. Mapping both `left` and `right` onto `same` is rejected rather than silently dropping one output or merging them.

## Key Differences from Rust, Zig, C, and C++

- **C**: Preprocessor macros perform textual token replacement without lexical scope, binding identity, or typed contexts.
- **Rust**: Declarative macros provide syntactic hygiene rules over token trees, rather than first-class typed runtime contexts `< Ψ |- R >` with simultaneous dependent substitution ([Rust Macro Hygiene](https://doc.rust-lang.org/reference/macros-by-example.html#hygiene)).
- **C++ and Zig**: C++ templates and Zig `comptime` can pass compile-time values and types explicitly into generated code, but do not model ordered runtime-dependent binding contexts `Ψ` with explicit object-identity preservation across quote and splice boundaries.

## Runtime Implementation Guidance

All context substitution resolves completely at compile time; the compiled runtime program operates directly on the actual objects supplied at each splice site:

- Ordinary parameters and local variables inside a spliced body receive fresh runtime storage identities upon each instantiation.
- Pointer targets and runtime-identity-dependent objects never become "new" objects merely because a port was renamed during substitution.
- Cleanup obligations follow actual post-splice execution paths. The mere fact that a quoted body never reads an interface port does not prove that an affine resource associated with that port can skip cleanup.

## Compiler Implementation Guidance

The compiler processes contexts and substitutions in six structured steps:

1. **Identity Classification**: Assign distinct, stable internal identities to substitutable interface ports, internal local bindings, fixed external runtime dependencies, and global declarations.
2. **Simultaneous Map Construction**: Combine valid default correspondences with explicit `[ port = target ]` entries into a single simultaneous substitution map, diagnosing duplicate entries, missing ports, and ambiguous targets.
3. **Order-Respecting Context Check**: Check each entry of `Ψ` in dependency order from left to right. Never freely reorder multiple unknown context fragments without formal basis.
4. **Freshening Internal Locals**: Allocate fresh internal identities for every local variable declared inside the spliced body while preserving the original provenance of fixed outer declarations.
5. **Uniform Application**: Apply the same simultaneous substitution across the body, the result type, dependent type arguments, and the control interface (while preserving closed control boundaries and `unsafe` marks).
6. **Post-Splice Re-Verification**: Re-run aliasing, move/initialization, reachability, drop-elaboration, error-row, and effect-row verification on the concrete post-splice access graph.

Program-state obligations arising from context substitution belong to the program verification and resource-management layers. Propositional Type Constraints (PTC) handle only the type-level propositions involved and must never act as a general solver for arbitrary bindings, memory validity, or control flow.

## Related Specifications

- [CMTT Overview](index.md)
- [Quotation and Generation Stages](quotation-and-stages.md)
- [Pattern Code and Quoted Arms](patterns-and-arms.md)
- [`Any`, `any`, and Evidence for Code Splicing](any-and-code-evidence.md)
- [Parameterized Code, Templates, and Rule Splicing](quote-functions-and-templates.md)
- [Runtime-Dependent Types](../type/runtime-dependent-type.md)
- [Bindings](../resource-management/bindings.md)

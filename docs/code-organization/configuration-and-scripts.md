# Configuration, Scripts, and Builds

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/configuration-and-scripts.md)

## Overview

Building a real project is often multi-staged: before the compiler can parse and type-check application sources, build tasks may need to evaluate engineering configuration, compile construction macros, or generate additional `.fl` source files. Flurry treats these preparation steps as first-class, typed parts of the project rather than ad-hoc external shell glue.

Package configuration files (`package.fl`) are written in `comptime` Flurry using the `build` package interfaces, and build scripts can both prepare compiler inputs (macros, generated code, artifacts) and expose standalone engineering tasks. Execution order between every configuration step, script, macro build, and consumer compilation is governed strictly by explicit artifact dependencies.

## Syntax

```text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
comptime_block -> comptime { (definition | statement)* }
const_def -> const id (: expr)? = expr
macro_import -> @use path
```

Configuration files reuse ordinary Flurry expressions, `comptime` functions, control flow, and the typed project APIs provided by `build`. `package.fl` is the package manifest file; this specification defines the computation, preparation, and artifact-delivery contracts, while concrete manifest fields and builder methods follow the APIs declared in the `build` package.

## Formal Specification

### Configuration Evaluation vs. Build-Instance Observation

Flurry separates two directions of build interaction cleanly:

| Direction | Where it runs | What it does |
|---|---|---|
| **Configuration computation** (`package.fl`, build setup) | `comptime` evaluation inside `luna`'s build layer | Extracts helper functions, computes targets, dependencies, feature flags, and task graphs for a build |
| **Build-instance observation** (`build.*` inside compiled sources) | `comptime` / type-checking of a concrete build instance | Reads the immutable inputs already bound to that defining package's build instance |

`luna` consumes the project description and task graph within the same single-binary CLI that runs language checking and compilation. Because each build instance has its own bound inputs, configuration never degrades into a single mutable global object shared across unrelated packages or targets.

### Build Preparation Stages and Contracts

Every multi-stage build orchestrated by `luna` progresses through explicit, dependency-checked stages:

| Stage | Inputs | Validated outputs | Can depend on consumer `src/`? |
|---|---|---|---|
| 1. Manifest configuration (`package.fl`) | Project directory, CLI flags, host/target specs, dependency descriptors | Target graph, feature sets, script & generator registrations | No (defines targets and inputs for `src/`) |
| 2. Host tool & macro script build | Script sources, tool dependencies, host toolchain | Executable build tasks and compiled construction macro interfaces (`@define_macro1`/`@define_macro2`) | No — attempting to depend on a consumer that imports the macro forms a preparation cycle |
| 3. Code generation tasks | Explicit declared inputs (schemas, templates, config values) | Registered generated `.fl` files with content digest & module path mapping | No — generated files feed *into* consumer parsing |
| 4. Consumer parsing & frontend checking | Handwritten `src/` + validated generated sources + compiled macro interfaces | Module trees, resolved names, checked types, comptime values | N/A (consumer stage) |
| 5. Target lowering & artifact emission | Checked IR, target ABI metadata, link inputs | Target executable, library, or test artifact | N/A (final stage) |

### Distinguishing the Three Script Lifecycle Phases

Because `scripts/` may contain developer utilities, release tasks, benchmarks, code generators, and macro builders side by side, `luna` keeps three actions strictly decoupled:

1. **Discovery**: Scans script locations (or reads manifest task registrations) to learn which named tasks and script entry points exist. Discovery performs **zero** script execution and **zero** side effects.
2. **Compilation**: Compiles only the specific script(s) required by the selected target or explicitly invoked CLI task—using the **host** compiler target so the script can execute on the build machine.
3. **Execution**: Runs the compiled script with its declared inputs, captures its validated outputs (compiled macro interfaces, generated `.fl` files, or build artifacts), and publishes them to downstream graph nodes.

### Scripts: Discovery, Compilation, and Execution Are Distinct

Build scripts may prepare construction macros, generate source files or binary assets, or define standalone developer/CI tasks. Flurry enforces three strict separations:

1. **Three distinct actions**: *Discovering* script files, *compiling* a script, and *executing* a script are separate steps. Scanning a project directory never blindly executes every script it finds.
2. **Explicit artifact handoff**: Every build task explicitly declares what it delivers to downstream steps—such as a compiled macro interface, a registered generated source file, or another build input.
3. **No implicit scope leakage**: Local variables, functions, or constants defined inside a build script are **not** automatically injected into the package root of `src/`. Generated declarations enter the program *only* after the build graph explicitly registers the generated file into a target's source set and the frontend parses and checks it.

### Construction Macros and Generated Sources

- **Macros must be ready before consumer parsing**: A construction macro (`@define_macro1` / `@define_macro2`) alters parsing or syntax expansion, so it must be compiled and delivered *before* any consumer source file that imports it is parsed. It may come from a dependency package or from a script in the same package scheduled ahead of `src/`. Ordinary `use` cannot substitute for this build-preparation edge; file-level `@use path;` imports the already-prepared macro interface into the consumer file (see [Construction Macros](../macro/construction-macro.md)).
- **Generated sources undergo full frontend checking**: Registering a generated `.fl` file into a target places it at a well-defined module path where it is subject to the exact same syntax, module-slot conflict, visibility, name-resolution, and type-checking rules as handwritten code. A generator script returning a string without error never guarantees that the string is valid Flurry source code.

### Dependency Cycles and Failure Propagation

- **Preparation dependency cycles are rejected**: If parsing source `A` requires first executing task `B` (for example, to prepare a macro or generated file), and preparing `B` requires first parsing that same `A`, the build graph contains an unresolvable **preparation cycle** and is statically rejected. The fact that static name resolution permits mutual `use` cycles between modules never makes an execution/preparation cycle solvable.
- **Strict failure propagation (no stale fallback)**: Whenever a preparation task fails, a required `comptime` evaluation fails, or an input is missing, every downstream consumer step depending on that task must fail as well. The build system must **never** continue silently using a stale artifact from a previous build or a placeholder empty file.
- **External side-effect rollback**: If a user script performs arbitrary external I/O side effects before failing, rollback of those external side effects belongs to that task's own contract—the build system does not pretend arbitrary scripts are transactional.

### Failure Modes and Diagnostic Guarantees

| Failure condition | Required build-system response | Forbidden behavior |
|---|---|---|
| Preparation dependency cycle (`A` parse -> `B` script -> `A` parse) | Reject statically with the exact directed cycle chain | Retrying in a loop or reusing a previous build's macro artifact |
| Build script or generator exits with error | Mark all dependent targets unavailable and fail build | Falling back to a stale generated `.fl` file left on disk |
| Required `comptime` configuration hits step/memory/recursion budget | Report failing task, call stack, and concrete inputs | Publishing truncated generated text or partial configuration |
| Generator produces syntactically or type-invalid Flurry text | Report standard Flurry syntax/type diagnostics citing generated module provenance | Bypassing frontend checks because the generator script succeeded |
| Cross-compiled build reads target properties inside a host script | Keep host execution metadata separate from target artifact metadata | Substituting host CPU/OS defaults for target metadata |

### Build Instances, Host/Target Separation, and Reuse

- **Input-driven reuse**: Configuration results and task outputs are cached and reused strictly based on their actual consumed inputs and dependencies.
- **Host execution vs. target artifact**: The host platform on which a build script executes and the target platform for which generated sources or binaries are produced are tracked separately. A host-side code generator can produce inputs for a cross-compiled target without ever leaking host architecture or OS properties into target metadata.
- **Target-scoped umbrella scheduling**: Selecting a target belonging to one umbrella member schedules *only* the preparation tasks and packages required by that target. Shared umbrella configuration may affect multiple targets, and changing shared configuration invalidates every affected target according to real dependencies—without merging package identities across members.

## Common Examples

### Comptime Feature Computation Consuming Multiple Build Inputs

Configuration helpers can combine multiple build flags and target properties into structured compile-time constants before registering build tasks:

```flurry
pure comptime fn choose_ring_capacity(debug: bool, compact: bool) -> u32 {
    when {
        compact => 16u32,
        debug => 64u32,
        else => 1024u32,
    }
}

const DEFAULT_RING_CAPACITY: u32 = choose_ring_capacity(
    build.mode matches .debug,
    false,
);
```

When `build.mode` changes from `.debug` to `.release`, `DEFAULT_RING_CAPACITY` invalidates only tasks and definitions that actually read it—never forcing unrelated targets in an umbrella to rebuild unnecessarily.

### Factoring Reusable Logic in Configuration

```flurry
pure comptime fn buffer_limit(debug: bool) -> u32 {
    if debug {
        8u32
    } else {
        64u32
    }
}

const BUFFER_LIMIT: u32 = buffer_limit(build.mode matches .debug);
```

Configuration logic is ordinary `comptime` Flurry: shared policies can be factored into `pure comptime fn` helpers instead of duplicating configuration blocks across profiles. Parameter checking, evaluation, and failure diagnostics follow standard `comptime` semantics.

### Build-Script Task Contracts vs. Runtime Code Generation

When designing build scripts and generated modules, maintain a strict boundary between what executes at **build time** (host environment) and what executes at **runtime** (target environment):

| Activity | Execution phase & environment | Permitted outputs / effects |
|---|---|---|
| Evaluating `package.fl` functions (`pure comptime fn`) | Build configuration phase (host) | Target descriptors, feature flags, dependency graphs, task registrations |
| Running a macro-preparation script (`@define_macro1`/`@define_macro2`) | Build preparation phase (host, ahead of consumer parsing) | Validated macro interfaces imported via `@use` in consumer files |
| Running a source-generation script | Build preparation phase (host, ahead of consumer parsing) | Generated `.fl` files explicitly registered into target module paths |
| Executing generated runtime functions in `generated.*` | Target runtime (compiled artifact) | Ordinary target program behavior; never executed early during build |

### Multi-Step Code Generation + Public Facade Example

A typical generated-code workflow combines a generator script, explicit target registration, and a clean hand-written public facade in `src/lib.fl`:

1. **Generator helper (inside a build script)**:

```flurry
comptime fn emit_version_module(major: u32, minor: u32) -> str {
    -- In a real build script, formats or constructs the source string from inputs.
    "pub const VERSION_MAJOR: u32 = 1u32;\npub const VERSION_MINOR: u32 = 4u32;\n"
}
```

2. **Registered generated file** (mapped by the build task to module path `generated.version` inside the target's source set):

```flurry
pub const VERSION_MAJOR: u32 = 1u32;
pub const VERSION_MINOR: u32 = 4u32;
```

3. **Handwritten package root (`src/lib.fl`)** re-exporting explicitly:

```flurry
pub use generated.version.{VERSION_MAJOR, VERSION_MINOR};

pub fn version_pair() -> (u32, u32) {
    (VERSION_MAJOR, VERSION_MINOR)
}
```

Trace of what guarantees hold across this workflow:

- `generated.version` enters the module tree *only* after the generator task succeeds and registers the output file with the target.
- If the generator script fails on a subsequent edit, `luna` invalidates `generated.version` and fails the build—never compiling against a stale file left in a build directory.
- If the generator script emits invalid syntax or a type error (for example, `pub const VERSION_MAJOR: u32 = "bad";`), the frontend catches it during consumer checking with diagnostics pointing back to the generated artifact and its producing task.
- Because `src/lib.fl` uses explicit `pub use generated.version.{VERSION_MAJOR, VERSION_MINOR};`, the package's public interface stays closed in a single pass (`E4015`-compliant).

### Separating Source Generation from Module Registration

Helper function inside a generator script:

```flurry
comptime fn packet_source() -> str {
    "pub struct Packet {}"
}
```

Evaluating `packet_source()` produces only a `str` value. Defining or calling `packet_source()` does **not** magically create a `Packet` type in any module. Only after the build task captures this text, emits the generated file, and registers it into the target's source set (for example, mapped to module `generated.packet`) does the frontend parse:

```flurry
pub struct Packet {}
```

The package root can then expose a stable public entry point using an ordinary explicit re-export:

```flurry
pub use generated.packet.Packet;
```

Here `generated.packet` is the module path assigned when the build registered the generated file—not the generator script's internal function name.

### Preparing a Construction Macro Before Parsing Its Consumer

In a macro-preparation script (or dependency package):

```flurry
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined = patterns.fold({{ (not _) }}, |acc, pattern_ast| {
            {{ $acc or $pattern_ast }}
        });
        {{ $combined => }}
    }
};
```

Once the build delivers this macro interface and the consumer file imports it via `@use`, the consumer can write:

```flurry
use std.prelude.*;

test macro_alternatives_consumer {
    let answer = "yes";
    if answer is do {
        @alternatives("yes", "Y") println("accepted"),
        _ => println("unknown"),
    }
}
```

The exact `@use` path matches the macro entry point published by the preparation task (see [Construction Macros](../macro/construction-macro.md) for full macro contracts). Because the parser itself requires `alternatives` to parse `test macro_alternatives_consumer`, the build scheduler guarantees that the macro task finishes before consumer parsing starts.

### Umbrella Shared Configuration Without Merging Package Identities

In an umbrella containing two sibling packages `service_a` and `service_b`, shared `comptime` configuration helpers can compute common compiler flags or feature profiles:

```flurry
-- Shared comptime configuration policy helper:
pure comptime fn enable_audit_log(is_debug: bool, strict_mode: bool) -> bool {
    is_debug or strict_mode
}
```

When the developer runs `luna` targeting only `service_a`:

1. `luna` collects only the preparation tasks, macro scripts, generated sources, and dependencies required by `service_a`.
2. `service_b`'s scripts and source files are not compiled or executed unless `service_a` explicitly depends on `service_b`.
3. If the shared policy helper `enable_audit_log` changes, `luna` invalidates cached outputs for both `service_a` and `service_b` (on their next builds), while still preserving `service_a` and `service_b` as completely separate packages with separate nominal identities and visibility boundaries.

### Valid Acyclic Pipelines vs. Rejected Self-Hosting Cycle

```text
Valid:    tool dependency -> macro script -> macro interface -> consumer parse -> consumer type-check
Valid:    generator task  -> registered source -> source parse -> type-check
Rejected: consumer parse  -> macro script build -> same consumer parse
```

In the third chain, every step waits for a downstream artifact that cannot be produced until that step finishes; no valid execution order exists.

### Rejected Patterns in Scripts and Configuration

```flurry
-- Rejected 1: expecting a build script's local helper to appear automatically in `src/`.
-- Script local:
--   const SCRIPT_MAGIC: u32 = 99u32;
-- In `src/main.fl`:
--   use SCRIPT_MAGIC;  -- Error: script locals are never injected into `src/` package root.

-- Rejected 2: using ordinary `use` instead of `@use` and a build-preparation edge
-- for a construction macro that affects consumer parsing.
-- Construction macros must be prepared ahead of consumer parsing and imported via `@use`.

-- Rejected 3: registering a generated file whose module path collides with an existing
-- handwritten file module (for example, generating `generated/codec.fl` when
-- `src/generated/codec.fl` already occupies that module slot).
```

### Comparing Static Name Cycles vs. Build Preparation Cycles

| Cycle kind | Example | Allowed? | Subsystem responsible |
|---|---|---|---|
| **Static module import cycle** | `mod left { use .right.*; }` + `mod right { use .left.*; }` (seeded by a real decl) | **Allowed** | Frontend import fixed-point worklist ([Imports and Re-exports](imports-and-reexports.md)) |
| **Comptime evaluation cycle** | `const A: u32 = B + 1u32; const B: u32 = A + 1u32;` | **Rejected** | Comptime evaluator cycle detection |
| **Build preparation cycle** | Parsing `src/main.fl` needs `@my_macro`, whose script depends on parsing `src/main.fl` | **Rejected** | `luna` build task scheduler (`diagnose_required_unfinished_tasks`) |

Keeping these three dependency graphs separate ensures neither false rejections of legal mutual imports nor unsound attempts to resolve build bootstrap cycles via name-resolution fixed points.

### Task Scheduling & Invalidation Flowchart

```mermaid
flowchart TD
    Sel["Selected Target(s) in `luna`"] --> Collect["Collect required task closure (manifests, macros, generators, packages)"]
    Collect --> Ready["Seed ready queue with tasks whose inputs are available"]
    Ready --> Pop["Pop next ready task"]
    Pop --> Cache{"Valid cache hit on exact consumed inputs?"}
    Cache -->|"Yes"| Pub["Publish validated outputs"]
    Cache -->|"No"| Exec["Execute task (host env separate from target env)"]
    Exec --> Ok{"Succeeded within comptime/task resource limits?"}
    Ok -->|"No"| Fail["Mark task failed -> mark all dependents unavailable (NO stale fallback)"]
    Ok -->|"Yes"| Pub
    Pub --> Enq["Enqueue newly ready downstream consumers"]
    Enq --> More{"Ready queue non-empty?"}
    More -->|"Yes"| Pop
    More -->|"No"| Final["Diagnose any required unfinished tasks (report exact dependency cycle)"]
```

### Diagnostic Requirements on Build Failures

When `luna` aborts a build due to configuration, script, or macro failure, the diagnostic must include:

1. **Task identity**: Which exact script, configuration item, or macro preparation task failed.
2. **Concrete trigger**: Whether the failure was a preparation dependency cycle (printing the exact directed chain), a script execution failure, a missing declared input, or a `comptime` resource-limit exhaustion (with call stack and input summary).
3. **Downstream impact**: Which consumer targets were marked unavailable so developers immediately understand why dependent compilation did not proceed and why no stale artifact was reused.

### Complete Cache Key Checklist

To guarantee soundness under incremental builds, every cached task record must track:

1. Exact consumed configuration keys and computed values (not merely raw `package.fl` text).
2. Content digests of every source file and template read by the task.
3. Scanned directory entry snapshots for all relevant source roots.
4. Resolved macro interface digests for every `@use` dependency.
5. Distinct host-execution vs. target-artifact environment descriptors.
6. Explicit provenance tags (`target_id`, assigned `module_path`, `generator_task_id`) for every emitted generated source file.

## Key Differences from Rust, Zig, C, and C++

- **Cargo (Rust)**: Cargo separates declarative `Cargo.toml` manifests from imperative `build.rs` scripts. Flurry writes package configuration directly in `comptime` Flurry using the `build` package interfaces. See [Cargo Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html) and [Cargo Build Scripts](https://doc.rust-lang.org/cargo/reference/build-scripts.html).
- **Zig**: Zig's `build.zig` similarly expresses build graphs in the language itself. Flurry additionally integrates construction-macro preparation edges directly ahead of consumer parsing in `luna`'s build scheduler. See [Zig Build System](https://ziglang.org/learn/build-system/).
- **C and C++**: CMake `add_custom_command` rules declare generated sources and build-step ordering externally; Flurry coordinates configuration, macro preparation, and code generation directly through `comptime` configuration and `luna`'s unified build layer. See [CMake Custom Commands](https://cmake.org/cmake/help/latest/command/add_custom_command.html).

## Runtime Implementation Design Guide

- **Strict build-time vs. runtime separation**: Build scripts execute strictly during build preparation and are never deferred to run on every startup of the compiled application. Conversely, runtime expressions inside generated `.fl` files remain ordinary runtime code—originating from a generator script does not cause them to execute early during the build.
- **Clean runtime deliverables**: Artifacts handed to the runtime/codegen backend contain only resolved target code, static data, and target ABI metadata. Macro definitions, configuration evaluation frames, and directory-discovery state are build-time artifacts and never ship as runtime objects inside the compiled binary.

## Compiler Implementation Guide

### Task Scheduling Contract

Model every unit of build work as a typed task node with explicit **inputs**, **validated outputs**, and **failure state**. Establish explicit dependency edges between macro preparation, code generation, consumer parsing, and downstream semantic checking so no consumer begins until every upstream artifact is published:

```text
schedule(selected_targets):
    required = collect_required_tasks(selected_targets)
    ready = tasks_whose_inputs_are_available(required)
    while ready is not empty:
        task = ready.pop()
        result = execute_or_reuse(task, task.actual_inputs)
        if result failed:
            mark_dependents_unavailable(task)
        else:
            publish_validated_outputs(task, result)
            enqueue_newly_ready_consumers(task)
    diagnose_required_unfinished_tasks()
```

Key scheduling invariants:

- **Actionable cycle diagnostics**: When `diagnose_required_unfinished_tasks()` detects a directed cycle, report the exact chain of *"step X requires artifact Y produced by step Z"*. Never inject static name-resolution import cycles into this execution dependency graph—module name cycles are solved by the import fixed-point engine instead.
- **Dynamic graph expansion without hiding cycles**: Evaluating configuration may discover additional required tasks. Re-check predecessor invariants after each graph expansion; never rely on bounded retry loops to mask genuine bootstrap cycles.
- **Scheduling complexity**: For a constructed task graph with $V$ task nodes and $E$ dependency edges, reachability collection and topological scheduling run in $O(V + E)$ time (with configuration evaluation, macro execution, generated-output volume, and compilation work accounted separately).

### Artifacts, Cache Invalidation, and Resource Limits

- **Validated artifact records**: Every generated-source artifact records its exact content digest, owning target, assigned module path, and generator provenance. The mere existence of a file at an output path on disk is never sufficient evidence that the current build task succeeded. Whenever an input changes, invalidate every affected artifact first, then reschedule only the required consumers.
- **Complete cache dependency sets**: Cache keys must capture actual read configuration fields, source file contents, scanned directory entries, consumed macro interfaces, and relevant host/target environment properties. Hashing only the raw text of `package.fl` is unsound because it misses changes in helper functions or external inputs invoked during configuration evaluation.
- **Resource-exhaustion diagnostics**: If a required `comptime` configuration or generator evaluation hits a step, memory, or recursion limit, diagnose the failing task, call stack, and inputs—never publish truncated generated source text or partial configuration as a valid build output.

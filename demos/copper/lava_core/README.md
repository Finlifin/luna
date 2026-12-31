# Lava command kernel

This package supplies the Copper editor's extension graph, command palette, key chord hints and live help. It uses Flurry and the sysroot only. The editor supplies concrete window, document and terminal actions.

## Compile an extension into Lava

`Kernel.new()` installs the default [catalog](src/catalog.fl). To add a plugin, include its type in `Kernel.with_plugins<.Ps = [...]>()` where the application constructs the kernel. The following example builds in a separate Flurry package that depends on `lava_core` and `std`.

```flurry
use lava_core.{Kernel, Plugin, Registrar, RegistryErr}
use meta;
use std.prelude.*;

struct Manual {}

fn manual(topic: String) -> String = std.fmt.format("edit docs/{}.md", topic.as_str());

impl Plugin for Manual {
    pure comptime fn name() -> str = "manual";
    pure comptime fn dependencies() -> meta.List<Type> = [lava_core.catalog.Document];

    fn install(r: *Registrar) -> !RegistryErr void {
        r.command("Manual", "Open a project document", manual, .aliases = "Guide", .keys = "<Space>hM")!;
        r.bind("<Space>hi", "Manual intro")!
    }
}

fn with_manual() -> !RegistryErr Kernel = Kernel.with_plugins<.Ps = [Manual]>();
```

Rebuild the editor after changing this list. With the example installed, `:Guide start` opens `docs/start.md`, and `<Space>hi` opens `docs/intro.md`. Try `:help <Space>hi` and `:Lazy` to inspect the binding and dependency. Disabling `manual` restores the previous `<Space>hi` command.

The compiler specializes the installer for the plugin types and their transitive dependencies. It rejects cycles and types that do not implement `Plugin`. Dependencies default to an empty list. A shared dependency installs once even if another root also lists it. At startup, the installer builds the mutable activation and dispatch tables. A duplicate name, conflicting alias or ambiguous key prefix returns a `RegistryErr` before publishing the kernel.

- `r.command` links a Flurry function that receives the argument tail and produces an Ex command. The returned command goes through normal alias, recursion and activation checks.
- `r.host` declares a command implemented directly by the editor. It accepts the same metadata as `r.command` without the handler. Add the matching action to the host dispatcher.
- `r.bind` assigns one or more whitespace-separated chords to a command with optional arguments. The plugin owns these bindings and its help entries.

The [compiled plugin test](src/tests.fl) exercises dependencies, command execution, help, shadowed shortcuts, activation and rejection paths. No script interpreter or runtime extension loader is required.

## Optional session shortcuts

`Kernel.configure` accepts one directive per line. A leading colon is optional. Blank lines and full lines beginning with `#` or `--` are ignored. For example, the following configuration adds a shortcut for a project manual and replaces an existing shortcut.

```text
command Guide edit docs/index.md
map <Space>fG Guide
map <Space>ff Telescope live_grep
unmap <Space>go
disable zen
```

Use compact Lava chord notation without spaces between keys. An exact binding shadows its previous owner until the new owner is disabled. Rejecting ambiguous prefixes keeps every complete command reachable. Aliases forward their arguments, including spaces within paths and a trailing command bang. Cycles fail at dispatch. A configuration error leaves the previous registry intact. `Kernel.control` applies a single directive at runtime.

## Dispatch and activation

`enable` activates transitive dependencies in registration order. `disable` rejects removal when an active extension still depends on the provider. Disabled providers disappear from lookup and completion. Their records remain available to `extensions()` and `help(topic)` for inspection and reactivation.

Use `lookup(keys)` followed by `expand(command)` before dispatch. The latter returns a typed error for a disabled or recursive action and preserves unregistered text for the host's Ex parser. `resolve(command)` returns an empty string on either failure. `commands()` and `bindings()` return rows with a tab between the primary item and annotation. `prefix(keys)` and `hints(keys)` describe the next possible keystrokes.

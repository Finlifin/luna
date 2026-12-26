# toml_cfg

Decode directly with `from_str(App, text)!`, or call `doc.decode(App)!`
on a parsed document or a LayeredConfig after adding all layers.

```flurry
struct Server { pub host: String, pub port: u16 = 8080u16, pub tls: ?bool }
struct App { pub server: Server }
derive ConfigLoad<.toml>.use(toml_cfg.config_load) for App;
```

Public fields map to keys in the current table. Missing fields use their
declared constant default, then null for optionals, otherwise KeyNotFound.
A present key with the wrong type or range yields TypeMismatch. Additional
keys are ignored. Strings are owned. Implement TomlDecode for custom scalars.
The allocator clause on ConfigLoad controls the parsing document.

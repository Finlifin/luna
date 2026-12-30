"""Exercise hover, signature help and indexed UTF-16 ranges over real Neo stdio."""
import json
from pathlib import Path
import signal
import sys
import tempfile

from burst import changed, document, frame, opened
from workspace_probe import deadline, server


def run(binary, root):
    api = root / "api.fl"
    main = root / "lib.fl"
    (root / "package.fl").write_text(
        'pub const PACKAGE = { name: "editor", version: "0.1.0", entry: "lib.fl", implicit_prelude: false }\n')
    provider = (
        "pub fn previous() {} -- trailing\r\n"
        "--- detached\r\n\r\n"
        "--- Return **x**. 🙂\r\n"
        "-- Second line.\r\n"
        "pub pure fn identity(x: u32) -> u32 { x }\r\n"
        "{- A pair. {- nested -} -}\r\n"
        "pub struct Pair { a: u32, b: u32 }\r\n"
        "pub struct Boxed where T { value: T }\r\n"
        "pub trait Marker {}\r\n"
    )
    caller = "pub mod api; use api.identity as pick;\nfn run() -> u32 { {- 🙂 -} pick(7u32) }\nfn local() -> u32 { let v = pick(2u32); v }\n"
    api.write_text(provider)
    main.write_text(caller)
    with server(binary, root, use_sysroot=False) as (_, send, receive, _, _):
        def ask(method, path, source, marker, **params):
            prefix = source[:source.index(marker)]
            pos = dict(line=prefix.count("\n"), character=len(prefix.split("\n")[-1].encode("utf-16-le")) // 2)
            send(frame("textDocument/" + method, dict(textDocument=document(path), position=pos, **params),
                       id=method))
            while True:
                packet = receive()
                if packet.get("method") == "textDocument/publishDiagnostics":
                    assert not packet["params"]["diagnostics"], packet
                    continue
                assert packet.get("id") == method and "result" in packet, packet
                return packet["result"]

        send(opened(api, provider) + opened(main, caller))
        at = (main, caller, "pick(7")

        def show(label, result):
            print(label, json.dumps(result, ensure_ascii=False), flush=True)
            return result

        show("alias", ask("hover", *at))
        show("call", ask("signatureHelp", main, caller, "7u32"))
        for marker in ["previous", "identity", "Pair", "Boxed", "Marker"]:
            show(marker, ask("hover", api, provider, marker))
        for marker in ["--- Return", "Second line", "A pair."]:
            show(marker, ask("hover", api, provider, marker))
        show("symbols", ask("documentSymbol", api, provider, "identity"))
        show("type definition", ask("typeDefinition", *at))
        show("implementation", ask("implementation", *at))
        show("selection", ask("selectionRange", *at, positions=[dict(line=1, character=27)]))
        show("hints", ask("inlayHint", *at, range=dict(
            start=dict(line=0, character=0), end=dict(line=3, character=0))))
        show("local", ask("hover", main, caller, "v }"))
        items = ask("completion", *at)
        if isinstance(items, dict):
            items = items["items"]
        show("matching completions", [i for i in items if i["label"] in ("identity", "pick")])
        show("references", ask("references", *at, context=dict(includeDeclaration=True)))
        dest = ask("definition", *at)[0]
        assert dest["uri"] == api.as_uri() and dest["range"]["start"] == dict(line=5, character=12), dest
        highlights = show("highlights", ask("documentHighlight", *at))
        assert any(h["range"]["start"] == dict(line=1, character=27) for h in highlights), highlights
        updated = provider.replace("Return **x**.", "Updated.")
        send(changed(api, 2, updated))
        show("updated alias", ask("hover", *at))


if __name__ == "__main__":
    signal.signal(signal.SIGALRM, deadline)
    with tempfile.TemporaryDirectory() as directory:
        run(Path(sys.argv[1]).resolve(), Path(directory))

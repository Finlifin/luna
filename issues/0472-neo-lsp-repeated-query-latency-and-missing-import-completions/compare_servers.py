"""Compare initialized capabilities and Rust hover contents without running Cargo."""
import argparse
import json
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from burst import frame, read_packet
from workspace_probe import deadline


def inspect(command, root, *, rust=False):
    source = root / "lib.rs"
    code = ("/// Return **x**. 🙂\npub fn identity(x: u32) -> u32 { x }\n"
            "/// A pair.\npub struct Pair { pub a: u32, pub b: u32 }\n"
            "pub fn run() -> u32 { identity(7) }\n")
    settings = {}
    if rust:
        source.write_text(code)
        settings = {"checkOnSave": False, "procMacro": {"enable": False},
                    "linkedProjects": [{"crates": [{"root_module": str(source), "edition": "2021",
                                                     "deps": [], "cfg": []}]}]}
    proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, cwd=root)
    seq = 0

    def send(method, params, **extra):
        proc.stdin.write(frame(method, params, **extra))
        proc.stdin.flush()

    def request(method, params=None):
        nonlocal seq
        seq += 1
        send(method, params, id=seq)
        while True:
            packet = read_packet(proc.stdout)
            if "method" in packet:
                if "id" in packet:
                    raise RuntimeError(packet)
                continue
            assert packet["id"] == seq, packet
            if packet.get("error", {}).get("code") in (-32801, -32802):
                return None
            return packet["result"]

    try:
        signal.alarm(25)
        caps = dict(textDocument=dict(hover=dict(contentFormat=["markdown"]),
                    codeAction=dict(codeActionLiteralSupport=dict(codeActionKind=dict(valueSet=["quickfix"])))))
        hello = request("initialize", dict(processId=None, rootUri=root.as_uri(), capabilities=caps,
                                            initializationOptions=settings))
        print(hello.get("serverInfo"), sorted(hello["capabilities"]), flush=True)
        send("initialized", {})
        if rust:
            doc = dict(uri=source.as_uri())
            send("textDocument/didOpen", dict(textDocument=dict(doc, version=1, text=code, languageId="rust")))
            for row, col in [(4, 24), (3, 12)]:
                result = None
                for _ in range(50):
                    time.sleep(.1)
                    result = request("textDocument/hover",
                                     dict(textDocument=doc, position=dict(line=row, character=col)))
                    if result:
                        break
                print(code.splitlines()[row], json.dumps(result, ensure_ascii=False), flush=True)
        request("shutdown")
        send("exit", None)
        proc.stdin.close()
        assert proc.wait(timeout=5) == 0
        return set(hello["capabilities"])
    finally:
        signal.alarm(0)
        if proc.poll() is None:
            proc.kill()
        proc.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rust-analyzer", default="rust-analyzer")
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, deadline)
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        neo = inspect([args.binary.resolve(), "serve", "lsp", "--stdio"], root)
        ra = inspect([args.rust_analyzer], root, rust=True)
        print("Rust-only keys", sorted(ra - neo), "Neo-only keys", sorted(neo - ra))

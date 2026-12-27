"""Measure a Neo LSP process on Linux. No client document edits touch disk."""
import argparse
import hashlib
import json
import math
import os
import re
from pathlib import Path
import signal
import shutil
import subprocess
import tempfile
import threading
import time


def memory(field="MemAvailable:"):
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith(field):
            return int(line.split()[1]) / 1024
    raise RuntimeError("missing " + field)


def sample(pid):
    proc = Path("/proc") / str(pid)
    stats = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(stats[11]) + int(stats[12])) / os.sysconf("SC_CLK_TCK")
    fields = {}
    for row in (proc / "status").read_text().splitlines():
        if row.startswith(("VmRSS:", "VmHWM:")):
            fields[row.split(":")[0]] = int(row.split()[1]) / 1024
    return fields.get("VmRSS", 0), fields.get("VmHWM", 0), cpu


def run(binary, root, source, needle, symbol, fixture, methods, *, profile=None, page_faults=False,
        queries_only=False, open_only=False, explicit_cache=True, jobs=None,
        request_timeout=150, hint_lines=(), hot=0, edits=0, rename_rounds=0, disk_peers=False, repair=False):
    reserve = max(4096, memory("MemTotal:") * .10)
    if memory() < reserve:
        raise RuntimeError("insufficient available memory")
    text = source.read_text()
    needle_start = text.index(needle)
    before = text[:needle_start + needle.index(symbol)]
    line = before.count("\n")
    start = len(before.split("\n")[-1].encode("utf-16-le")) // 2
    pos = dict(line=line, character=start + (2 if fixture else 1))
    with tempfile.TemporaryDirectory() as folder:
        if disk_peers:
            # Exercise atomic saves on closed dependencies without touching
            # the checkout. Never keep links back to the input tree.
            copy = Path(folder) / "workspace"
            trees = ["library", "packages", "ecosystem"]
            if symbol != "parse_argv":
                trees.append("compiler-neo")
            for tree in trees:
                shutil.copytree(root / tree, copy / tree, ignore=shutil.ignore_patterns("target", ".git", ".luna"))
            source = copy / source.relative_to(root)
            root = copy
        doc = {"uri": source.as_uri()}
        flags = ["--no-cache"] if fixture else ["--sysroot", root / "library"]
        if explicit_cache and not fixture:
            flags.extend(["--cache-dir", folder])
        if jobs is not None:
            flags.extend(["-j", str(jobs)])
        start_time = time.perf_counter()
        proc = subprocess.Popen([binary, "lsp", "--stdio", *flags], cwd=root,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        print("pid", proc.pid, "root", root, "file", source, "position", pos, flush=True)
        stop = threading.Event()
        samples = []

        def monitor():
            while not stop.wait(0.10):
                try:
                    rss, peak, cpu = sample(proc.pid)
                except (ProcessLookupError, FileNotFoundError):
                    return
                samples.append(rss)
                if memory() < reserve or rss > 10240:
                    print("memory stop", rss, peak, cpu, "available MiB", memory(), flush=True)
                    proc.kill()
                    return

        watcher = threading.Thread(target=monitor, daemon=True)
        watcher.start()
        seq = 0
        recorder = None

        timings = {}

        def call(method, params=None, *, notify=False, publication=False, idle=0, batch=b"", seen=None):
            nonlocal seq
            packet = dict(jsonrpc="2.0", method=method, params=params)
            if not notify:
                seq += 1
                packet["id"] = seq
            data = json.dumps(packet, ensure_ascii=False).encode()
            print("sending", method, flush=True)
            signal.alarm(request_timeout)
            initial = sample(proc.pid)
            mark = len(samples)
            begin = time.monotonic()
            if profile:
                print("BEGIN", method, begin, flush=True)
            proc.stdin.write(batch + b"Content-Length: %d\r\n\r\n" % len(data) + data)
            proc.stdin.flush()
            result = None
            if idle:
                time.sleep(idle)
            while not notify or publication:
                headers = {}
                while (row := proc.stdout.readline()) != b"\r\n":
                    if not row:
                        signal.alarm(0)
                        try:
                            code = proc.wait(timeout=10)
                        except subprocess.TimeoutExpired:
                            raise EOFError(f"{method}: stdout closed, process still running") from None
                        reason = signal.Signals(-code).name if code < 0 else f"exit {code}"
                        elapsed = time.monotonic() - begin
                        peak = max([initial[0], *samples[mark:]])
                        raise EOFError(f"{method} after {elapsed:.2f}s: {reason}, "
                                       f"sampled RSS peak {peak:.1f} MiB")
                    key, value = row.split(b":", 1)
                    headers[key.lower()] = value.strip()
                reply = json.loads(proc.stdout.read(int(headers[b"content-length"])))
                if seen is not None and reply.get("method") == "textDocument/publishDiagnostics":
                    p = reply["params"]
                    seen.append((p["uri"], p.get("version"), [x["code"] for x in p["diagnostics"]]))
                if publication:
                    if (reply.get("method") == "textDocument/publishDiagnostics"
                            and reply["params"]["uri"] == doc["uri"]):
                        result = reply["params"]["diagnostics"]
                        break
                elif reply.get("id") == seq:
                    if "error" in reply:
                        raise RuntimeError(reply["error"])
                    result = reply["result"]
                    break
            elapsed = time.monotonic() - begin
            timings.setdefault(method, []).append(elapsed * 1000)
            if profile:
                print("END", method, begin + elapsed, flush=True)
            signal.alarm(0)
            if method == "exit":
                return
            rss, peak, cpu = sample(proc.pid)
            load = 100 * (cpu - initial[2]) / max(elapsed, .001)
            print(f"{method} {elapsed * 1000:.2f} ms RSS {rss:.1f} MiB"
                  f" stepMax {max([initial[0], rss, *samples[mark:]]):.1f} MiB"
                  f" HWM {peak:.1f} MiB CPU {load:.1f}%", flush=True)
            return result

        try:
            call("initialize", dict(processId=None, rootUri=root.as_uri(),
                                    workspaceFolders=[dict(uri=root.as_uri(), name=root.name)],
                                    capabilities={"general": {"positionEncodings": ["utf-16"]}}))
            print("launch to initialized response ms", round((time.perf_counter() - start_time) * 1000, 2))
            if profile:
                event = (["page-faults:u", "-c", "37"] if page_faults else
                         ["cpu-clock:u", "-F", "151"])
                recorder = subprocess.Popen(
                    ["perf", "record", "-e", *event, "--clockid", "mono",
                     "-o", profile, "-p", str(proc.pid)], stdin=subprocess.DEVNULL)
            call("initialized", {}, notify=True, idle=0 if fixture else 3)
            if recorder and recorder.poll() is not None:
                raise RuntimeError("perf did not attach to the LSP process")
            print("workspace matches before open", len(call("workspace/symbol", dict(query=symbol))))
            if not queries_only:
                opened = dict(doc, version=1, languageId="flurry", text=text)
                diags = call("textDocument/didOpen", dict(textDocument=opened), notify=True, publication=True)
                print("diagnostics", len(diags), [x.get("code") for x in diags[:4]], flush=True)
                digest = hashlib.sha256(json.dumps(diags, sort_keys=True).encode()).hexdigest()
                print("diagnostic digest", digest, flush=True)
                if explicit_cache and not fixture:
                    files = sorted(f for f in Path(folder).rglob("*") if f.is_file())
                    print("cache files", len(files), "bytes", sum(f.stat().st_size for f in files))
                    for f in files:
                        print("cache digest", f.relative_to(folder), hashlib.sha256(f.read_bytes()).hexdigest())
                if fixture:
                    assert not diags, diags[:2]
            at = dict(textDocument=doc, position=pos)
            expected = {}
            for method in methods:
                result = call("textDocument/" + method, at)
                if hot:
                    if method in expected:
                        assert result == expected[method], method
                    expected[method] = result
                if method == "completion":
                    labels = [item["label"] for item in result["items"]]
                    print("items", len(labels), "contains", symbol, symbol in labels, flush=True)
                elif method == "definition":
                    print("definition", str(result)[:190], flush=True)
                    if fixture:
                        assert result[0]["uri"] == source.with_name("api.fl").as_uri(), result
                else:
                    print("hover", str(result)[:130], flush=True)
            if hot:
                for method in expected:
                    assert expected[method], ("empty warmup", method)
                assert any(row["label"] == symbol for row in expected["completion"]["items"]), symbol
                timings.clear()
                for _ in range(hot):
                    for method in expected:
                        result = call("textDocument/" + method, at)
                        assert result == expected[method], ("unstable hot result", method)
                for method, values in timings.items():
                    ordered = sorted(values)
                    print("hot", method, "n", len(values),
                          "p50/p95/max ms", *(round(ordered[math.ceil(p * len(values))-1], 2)
                                              for p in (.5, .95, 1)), flush=True)
            for last in hint_lines:
                region = dict(start=dict(line=0, character=0), end=dict(line=last, character=0))
                hints = call("textDocument/inlayHint", dict(textDocument=doc, range=region))
                print("hint end line", last, "items", len(hints), flush=True)
            if rename_rounds:
                from burst import changed, opened, watched

                kit = symbol == "parse_argv"
                target = source.with_name("parse_cmd.fl" if kit else "arguments.fl")
                other = source.with_name("lib.fl" if kit else "tests.fl")
                # The migrated CLI package has additional callers. Keep the
                # benchmark valid for both the archived and current layout.
                peers = [target, other]
                if kit:
                    peers.extend(f for f in sorted(source.parent.rglob("*.fl"))
                                 if f not in (*peers, source) and re.search(r"\bparse_argv\b", f.read_text()))
                files = [*peers, source]
                print("rename buffers", [f.name for f in files], flush=True)
                originals = {f: f.read_text() for f in files}
                alias = symbol[:-1] + "x" if disk_peers else symbol + "_renamed"
                replacements = {}
                for f, content in originals.items():
                    if kit:
                        updated = re.sub(r"\bparse_argv\b", alias, content)
                    elif f == target:
                        updated = content.replace("fn parse(", f"fn {alias}(")
                    else:
                        updated = content.replace("arguments.parse(", f"arguments.{alias}(")
                    assert content != updated and alias not in content, f
                    replacements[f] = updated
                seen = []
                editors = [source] if disk_peers else files
                initial = b"" if disk_peers else b"".join(map(opened, peers))
                baseline = call("textDocument/definition", at, batch=initial, seen=seen)
                assert sorted(seen) == sorted((f.as_uri(), 1, []) for f in editors if f != source), seen
                assert len(baseline) == 1 and baseline[0]["uri"] == target.as_uri(), baseline
                for number in range(1, rename_rounds + 1):
                    version = number + 1
                    contents = replacements if number % 2 else originals
                    batch = b""
                    if disk_peers:
                        for f in peers:
                            temp = f.with_suffix(".saving")
                            temp.write_text(contents[f])
                            temp.replace(f)
                        # Alternate grouped notifications with per-file events.
                        batch = watched(peers) if number % 2 else b"".join(watched([f]) for f in peers)
                    batch += b"".join(changed(f, version, contents[f]) for f in editors)
                    seen = []
                    print("rename round", number, flush=True)
                    match = call("textDocument/definition", at, batch=batch, seen=seen)
                    assert sorted(seen) == sorted((f.as_uri(), version, []) for f in editors), seen
                    assert len(match) == 1 and match[0]["uri"] == target.as_uri(), match
                    span = match[0]["range"]
                    a, b = span["start"], span["end"]
                    assert a == baseline[0]["range"]["start"] and b["line"] == a["line"], span
                    row = contents[target].splitlines()[a["line"]].encode("utf-16-le")
                    word = row[2*a["character"]:2*b["character"]].decode("utf-16-le")
                    assert word == (alias if number % 2 else symbol), (word, match)
                assert all(f.read_text() == originals[f] for f in editors)
                if disk_peers:
                    assert all(f.read_text() == contents[f] for f in peers)
            if repair:
                for version, extra in enumerate(("(", "((", "", "((", ""), 2):
                    content = text[:needle_start] + extra + text[needle_start:]
                    edit = dict(textDocument=dict(doc, version=version), contentChanges=[dict(text=content)])
                    seen = []
                    updates = call("textDocument/didChange", edit, notify=True, publication=True, seen=seen)
                    codes = [x["code"] for x in updates]
                    assert seen == [(doc["uri"], version, codes)], seen
                    if extra:
                        assert any(c.startswith("E2") for c in codes), (version, updates[:2])
                    else:
                        assert updates == diags, (version, updates[:2])
                    print("repair", version, "diagnostics", codes, flush=True)
            elif not queries_only and not open_only and not rename_rounds:
                if fixture:
                    end = dict(line=line, character=start + len(symbol))
                    change = dict(range=dict(start=pos, end=end), text="")
                else:
                    offset = len(needle[:needle.index(symbol)].encode("utf-16-le")) // 2
                    point = dict(line=line, character=start - offset)
                    change = dict(range=dict(start=point, end=point), text=" ")
                edit = dict(textDocument=dict(doc, version=2), contentChanges=[change])
                diags = call("textDocument/didChange", edit, notify=True, publication=True)
                print("diagnostics after edit", len(diags), flush=True)
                if edits:
                    print("edit RSS", 1, sample(proc.pid)[0], flush=True)
                    for n in range(2, edits + 1):
                        end = dict(point, character=point["character"] + int(n % 2 == 0))
                        delta = dict(range=dict(start=point, end=end), text=" " if n % 2 else "")
                        edit = dict(textDocument=dict(doc, version=n+1), contentChanges=[delta])
                        updates = call("textDocument/didChange", edit, notify=True, publication=True)
                        if n % 2:
                            assert updates == diags, ("diagnostic drift", n)
                        else:
                            assert hashlib.sha256(json.dumps(updates, sort_keys=True).encode()).hexdigest() == digest, n
                        print("edit RSS", n, sample(proc.pid)[0], flush=True)
                if fixture:
                    after = call("textDocument/completion", at)
                    edited = [item["label"] for item in after["items"]]
                    print("completion at lo|ad and lo|", labels, edited, flush=True)
            if not queries_only:
                call("textDocument/didClose", dict(textDocument=doc), notify=True, publication=True)
            call("shutdown")
            call("exit", notify=True)
            proc.stdin.close()
            code = proc.wait(timeout=10)
            assert code == 0, code
            assert source.read_text() == text
            if fixture and (symbol not in labels or symbol not in edited):
                raise AssertionError(f"missing imported completion: {symbol}")
        except TimeoutError:
            if proc.poll() is None:
                print("timeout RSS, HWM (MiB), CPU (s)", sample(proc.pid), flush=True)
            raise
        finally:
            stop.set()
            signal.alarm(0)
            if proc.poll() is None:
                proc.kill()
            proc.wait()
            watcher.join()
            if recorder:
                try:
                    status = recorder.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    recorder.send_signal(signal.SIGINT)
                    try:
                        status = recorder.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        recorder.kill()
                        recorder.wait()
                        raise
                    if status in (-signal.SIGINT, 128 + signal.SIGINT) and profile.stat().st_size:
                        status = 0
                if status:
                    raise RuntimeError(f"perf exited with status {status}")


def timeout(_signum, _frame):
    raise TimeoutError("LSP request timed out")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("root", type=Path, nargs="?", default=Path.home() / "luna")
    cases = parser.add_mutually_exclusive_group()
    cases.add_argument("--fixture", action="store_true", help="check imported completion on wave6_query")
    cases.add_argument("--kit", action="store_true", help="open cli_kit tests instead of Neo main")
    subset = parser.add_mutually_exclusive_group()
    subset.add_argument("--queries-only", action="store_true", help="query files directly from disk")
    subset.add_argument("--edit-only", action="store_true", help="skip definition, completion and hover")
    subset.add_argument("--open-only", action="store_true", help="only open, await diagnostics and close")
    parser.add_argument("--hint-lines", type=int, nargs="+", default=[],
                        help="after warmup, request hints from line zero to each end line")
    parser.add_argument("--omit-cache-dir", action="store_true",
                        help="omit --cache-dir while keeping in-process reuse enabled")
    parser.add_argument("-j", "--jobs", type=int, help="pass the worker count to Neo")
    parser.add_argument("--request-timeout", type=int, default=150, help="timeout per request in seconds")
    parser.add_argument("--profile", type=Path, help="write per-process perf samples to a new file")
    parser.add_argument("--page-faults", action="store_true",
                        help="sample userspace page faults instead of CPU time with --profile")
    parser.add_argument("--hot", type=int, default=0, help="repeat and compare warm queries")
    parser.add_argument("--repair", action="store_true",
                        help="break syntax repeatedly and compare both repairs with the initial diagnostics")
    parser.add_argument("--edits", type=int, default=0, help="alternate insertion and removal, one publication per edit")
    parser.add_argument("--rename-rounds", type=int, default=0,
                        help="rename and restore a function in all affected buffers, checking the target after each batch")
    parser.add_argument("--disk-peers", action="store_true",
                        help="rename closed dependencies by atomic saves in a private source copy")
    args = parser.parse_args()
    if args.repair and (args.fixture or args.open_only or args.queries_only or args.edits or args.rename_rounds):
        parser.error("--repair requires a project open without other edits")
    if args.disk_peers and not args.rename_rounds:
        parser.error("--disk-peers requires --rename-rounds")
    if args.rename_rounds < 0 or (args.rename_rounds and (args.fixture or args.queries_only or
            args.open_only or args.edit_only or args.edits)):
        parser.error("--rename-rounds requires a full project session without --edits")
    if args.hot < 0 or args.edits < 0 or ((args.hot or args.edits) and
            (args.fixture or args.queries_only or args.open_only or args.edit_only)):
        parser.error("--hot and --edits require a full project session and nonnegative counts")
    if args.hint_lines and (args.fixture or args.open_only or args.edit_only or args.queries_only
                            or min(args.hint_lines) < 0):
        parser.error("--hint-lines requires a full project session and nonnegative lines")
    if args.page_faults and not args.profile:
        parser.error("--page-faults requires --profile")
    if args.profile and (args.fixture or args.profile.exists()):
        parser.error("--profile requires a project and a new output file")
    signal.signal(signal.SIGALRM, timeout)
    if args.request_timeout <= 0 or (args.jobs is not None and args.jobs <= 0):
        parser.error("jobs and request timeout must be positive")
    if args.fixture and (args.edit_only or args.queries_only or args.open_only):
        parser.error("--fixture tests completion and requires the full session")
    root = args.root.resolve()
    methods = [] if args.edit_only or args.open_only else [
        "definition", "definition", "completion", "completion", "hover", "hover",
    ]
    if args.profile and methods:
        methods = ["definition", "definition", "completion", "hover"]
    if args.queries_only:
        methods = ["definition", "definition", "completion"]
    flags = dict(profile=args.profile, page_faults=args.page_faults, queries_only=args.queries_only, open_only=args.open_only,
                 jobs=args.jobs, request_timeout=args.request_timeout,
                 explicit_cache=not args.omit_cache_dir, hint_lines=args.hint_lines,
                 hot=args.hot, edits=args.edits, rename_rounds=args.rename_rounds, disk_peers=args.disk_peers,
                 repair=args.repair)
    if args.fixture:
        root = Path(__file__).resolve().parents[2]
        run(args.binary.resolve(), root, root / "compiler-neo/driver/fixtures/wave6_query/src/lib.fl",
            "load(", "load", True, ["definition", "completion"], **flags)
    elif args.kit:
        run(args.binary.resolve(), root, root / "packages/cli_kit/src/tests.fl",
            "parse_argv(", "parse_argv", False, methods, **flags)
    else:
        run(args.binary.resolve(), root, root / "compiler-neo/luna/src/main.fl",
            "arguments.parse(", "parse", False, methods, **flags)

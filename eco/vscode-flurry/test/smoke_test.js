#!/usr/bin/env node
"use strict";

const assert = require("assert");
const fs = require("fs");
const Module = require("module");
const os = require("os");
const path = require("path");
const { pathToFileURL } = require("url");

const EXT_ROOT = path.resolve(__dirname, "..");
const REPO_ROOT = path.resolve(EXT_ROOT, "..", "..");

function readJson(relPath) {
  const full = path.join(EXT_ROOT, relPath);
  const text = fs.readFileSync(full, "utf8");
  return JSON.parse(text);
}

function verifyStaticAssets() {
  const pkg = readJson("package.json");
  assert.strictEqual(pkg.name, "vscode-flurry");
  assert.strictEqual(pkg.main, "./src/extension.js");
  assert.strictEqual(pkg.license, "MPL-2.0");
  assert.ok(Array.isArray(pkg.contributes.languages));
  assert.strictEqual(pkg.contributes.languages[0].id, "flurry");
  assert.ok(pkg.contributes.languages[0].extensions.includes(".fl"));
  assert.ok(
    pkg.contributes.configuration.properties["flurry.diagnostics.ignoreNameResolutionErrors"],
    "package.json must expose flurry.diagnostics.ignoreNameResolutionErrors"
  );
  assert.strictEqual(
    pkg.contributes.configuration.properties["flurry.diagnostics.ignoreNameResolutionErrors"].default,
    false
  );
  assert.ok(
    pkg.contributes.configuration.properties["flurry.format.timeoutMs"],
    "package.json must expose flurry.format.timeoutMs"
  );

  const langCfg = readJson("language-configuration.json");
  assert.strictEqual(langCfg.comments.lineComment, "--");
  assert.deepStrictEqual(langCfg.comments.blockComment, ["{-", "-}"]);
  new RegExp(langCfg.wordPattern);
  new RegExp(langCfg.folding.markers.start);
  new RegExp(langCfg.folding.markers.end);
  new RegExp(langCfg.indentationRules.increaseIndentPattern);
  new RegExp(langCfg.indentationRules.decreaseIndentPattern);

  const tm = readJson("syntaxes/flurry.tmLanguage.json");
  assert.strictEqual(tm.scopeName, "source.flurry");
  assert.ok(tm.repository && typeof tm.repository === "object");
  const tmStr = JSON.stringify(tm);
  assert.ok(tmStr.includes("bitvec"), "grammar must cover 'bitvec take view");
  assert.ok(tmStr.includes("tuple_indexed"), "grammar must cover 'tuple_indexed take view");
  assert.ok(tmStr.includes("attribute"), "grammar must cover 'attribute take view");
  assert.ok(tmStr.includes("NoReturn"), "grammar must cover NoReturn type");
  assert.ok(tmStr.includes("bf16"), "grammar must cover bf16 type");
  assert.ok(tmStr.includes("outcomes"), "grammar must cover outcomes keyword");

  const snippets = readJson("snippets/flurry.code-snippets");
  const snippetKeys = Object.keys(snippets);
  assert.ok(snippetKeys.length >= 15, "expected >= 15 Flurry snippets");
  for (const [key, entry] of Object.entries(snippets)) {
    const bodyText = Array.isArray(entry.body) ? entry.body.join("\n") : String(entry.body);
    assert.ok(
      !bodyText.includes("::"),
      `snippet "${key}" must use dot-separated Flurry paths, never '::'`
    );
    assert.ok(
      !/\b(?:Option|Result)\b/.test(bodyText),
      `snippet "${key}" must not reference non-existent Option/Result types`
    );
    assert.ok(
      !/^\s*match\s+\S+/m.test(bodyText),
      `snippet "${key}" must use postfix Flurry 'expr match {', never prefix 'match expr {'`
    );
    const expandedBody = bodyText.replace(/\$\{\d+:([^}]*)\}/g, "$1");
    assert.ok(
      !/\};\s*$/m.test(expandedBody),
      `snippet "${key}" must not emit stray trailing '};'`
    );
  }
}

async function testChunkedMockJsonRpcAndCancellation() {
  const { LspClient, ERR_CANCELLED, ERR_TIMED_OUT } = require(
    path.join(EXT_ROOT, "src", "lsp_client.js")
  );

  const decoder = new LspClient({});
  const received = [];
  decoder.on("notification:example", (params) => received.push(params));
  function wire(params) {
    const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", method: "example", params }));
    return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`), body]);
  }
  const large = { text: "表🙂".repeat(400000) };
  const stream = Buffer.concat([wire(large), wire({ index: 2 }), wire({ index: 3 })]);
  // The first header and UTF-8 code points straddle reads. The last
  // read contains the rest of the frame and two complete messages.
  decoder._onStdoutData(stream.subarray(0, 12));
  for (let offset = 12; offset < stream.length; offset += 8192) {
    decoder._onStdoutData(stream.subarray(offset, offset + 8192));
  }
  assert.deepStrictEqual(received, [large, { index: 2 }, { index: 3 }]);

  const mockServerScript = `
    let buf = Buffer.alloc(0);
    function send(obj) {
      const body = Buffer.from(JSON.stringify(obj), "utf8");
      const hdr = Buffer.from("Content-Length: " + body.length + "\\r\\n\\r\\n", "ascii");
      const full = Buffer.concat([hdr, body]);
      // Deliberately split frame in half to test client reassembly!
      const mid = Math.floor(full.length / 2);
      process.stdout.write(full.subarray(0, mid));
      setTimeout(() => process.stdout.write(full.subarray(mid)), 5);
    }
    process.stdin.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (true) {
        const idx = buf.indexOf("\\r\\n\\r\\n");
        if (idx === -1) return;
        const hdr = buf.subarray(0, idx).toString("ascii");
        const m = /content-length:\\s*(\\d+)/i.exec(hdr);
        const len = Number(m[1]);
        if (buf.length < idx + 4 + len) return;
        const msg = JSON.parse(buf.subarray(idx + 4, idx + 4 + len).toString("utf8"));
        buf = buf.subarray(idx + 4 + len);
        if (msg.method === "initialize") {
          send({ jsonrpc: "2.0", id: msg.id, result: { capabilities: { hoverProvider: true }, serverInfo: { name: "mock-luna", version: "0.2.0" } } });
        } else if (msg.method === "initialized") {
          send({ jsonrpc: "2.0", method: "textDocument/publishDiagnostics", params: { uri: "file:///tmp/demo.fl", diagnostics: [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } }, severity: 1, code: "E4005", message: "demo utf8 诊断 🚀" }] } });
        } else if (msg.method === "textDocument/hover") {
          send({ jsonrpc: "2.0", id: msg.id, result: { contents: { kind: "markdown", value: "fn demo() -> i32" } } });
        } else if (msg.method === "textDocument/formatting") {
          // Deliberately hang (never reply) to test cancellation and timeout settlement!
        } else if (msg.method === "shutdown") {
          send({ jsonrpc: "2.0", id: msg.id, result: null });
        } else if (msg.method === "exit") {
          process.exit(0);
        }
      }
    });
  `;

  const client = new LspClient({
    command: process.execPath,
    args: ["-e", mockServerScript],
    logger: (line) => console.error(line),
  });

  const diagPromise = new Promise((resolve) => {
    client.once("notification:textDocument/publishDiagnostics", resolve);
  });

  const initRes = await client.initialize({
    processId: process.pid,
    rootUri: null,
    capabilities: {},
  });
  assert.strictEqual(initRes.serverInfo.name, "mock-luna");

  const diag = await diagPromise;
  assert.strictEqual(diag.diagnostics.length, 1);
  assert.ok(diag.diagnostics[0].message.includes("诊断 🚀"));

  const hover = await client.sendRequest("textDocument/hover", {
    textDocument: { uri: "file:///tmp/demo.fl" },
    position: { line: 0, character: 1 },
  });
  assert.strictEqual(hover.contents.value, "fn demo() -> i32");

  // Regression test: VS Code CancellationToken must settle a hung formatting request IMMEDIATELY!
  let cancelCb = null;
  const fakeToken = {
    isCancellationRequested: false,
    onCancellationRequested(cb) {
      cancelCb = cb;
      return { dispose() {} };
    },
  };
  const cancelReq = client.sendRequest("textDocument/formatting", {}, fakeToken, 5000);
  setTimeout(() => {
    fakeToken.isCancellationRequested = true;
    cancelCb();
  }, 15);
  await assert.rejects(cancelReq, (err) => err && err.code === ERR_CANCELLED);

  // Regression test: timeoutMs must settle a hung request cleanly!
  await assert.rejects(
    client.sendRequest("textDocument/formatting", {}, undefined, 40),
    (err) => err && err.code === ERR_TIMED_OUT
  );

  await client.stop();
}

function testEditorEvents() {
  const { watchedFiles, currentDiagnostics } = require(path.join(EXT_ROOT, "src", "editor_events.js"));
  const sent = [];
  let client = {
    isRunning: () => true,
    sendNotification(method, params) {
      assert.strictEqual(method, "workspace/didChangeWatchedFiles");
      sent.push(params.changes);
    },
  };
  const pending = new Map();
  const watcher = watchedFiles(() => client, {
    setTimeout(f, ms) {
      const token = {};
      pending.set(token, { f, ms });
      return token;
    },
    clearTimeout(token) {
      pending.delete(token);
    },
  });
  const uri = "file:///src/a.fl";
  watcher.push(uri, 3);
  const deadline = [...pending.keys()].find((key) => pending.get(key).ms === 200);
  watcher.push(uri, 1);
  for (let i = 0; i < 32; ++i) watcher.push(`file:///src/part${i}.fl`, 2);
  assert.strictEqual(pending.size, 2);
  assert.strictEqual(sent.length, 0);
  pending.get(deadline).f();
  assert.strictEqual(sent.length, 1);
  assert.strictEqual(sent[0].length, 34);
  assert.deepStrictEqual(sent[0].slice(0, 2), [{ uri, type: 3 }, { uri, type: 1 }]);
  assert.strictEqual(pending.size, 0);
  watcher.push(uri, 2);
  [...pending.values()].find(({ ms }) => ms === 50).f();
  assert.strictEqual(sent.length, 2);
  watcher.push(uri, 2);
  client = { ...client };
  watcher.flush();
  assert.strictEqual(sent.length, 2, "old watcher batch must not cross a restart");
  watcher.push(uri, 1);
  watcher.dispose();
  assert.strictEqual(pending.size, 0);
  const documents = [{ uri, version: 12 }];
  assert.ok(currentDiagnostics({ uri, version: 12 }, documents));
  assert.ok(!currentDiagnostics({ uri, version: 11 }, documents));
  assert.ok(!currentDiagnostics({ uri, version: 12 }, []));
  assert.ok(currentDiagnostics({ uri }, []));
}

function testWatcherRegistrations() {
  const { watcherRegistrations } = require(path.join(EXT_ROOT, "src", "editor_events.js"));
  const observers = [];
  const vscode = {
    Uri: { parse: (value) => value },
    RelativePattern: class {
      constructor(base, pattern) {
        this.base = base;
        this.pattern = pattern;
      }
    },
    workspace: {
      createFileSystemWatcher(pattern, noCreate, noChange, noDelete) {
        const watcher = {
          pattern,
          ignored: [noCreate, noChange, noDelete],
          onDidCreate(fn) { this.create = fn; },
          onDidChange(fn) { this.change = fn; },
          onDidDelete(fn) { this.delete = fn; },
          dispose() { this.disposed = true; },
        };
        observers.push(watcher);
        return watcher;
      },
    },
  };
  const events = [];
  const client = watcherRegistrations(vscode, (...args) => events.push(args));
  const globPattern = { baseUri: "file:///tmp/project", pattern: "a.txt" };
  const registration = {
    method: "workspace/didChangeWatchedFiles", id: "a",
    registerOptions: { watchers: [{ globPattern }] },
  };
  client.request("client/registerCapability", { registrations: [registration] });
  assert.strictEqual(observers[0].pattern.base, globPattern.baseUri);
  assert.strictEqual(observers[0].pattern.pattern, globPattern.pattern);
  assert.deepStrictEqual(observers[0].ignored, [false, false, false]);
  observers[0].change("file:///tmp/project/a.txt");
  assert.deepStrictEqual(events, [["file:///tmp/project/a.txt", 2]]);
  client.request("client/unregisterCapability", { unregisterations: [registration] });
  assert.ok(observers[0].disposed);
  assert.throws(() => client.request("client/registerCapability", {
    registrations: [registration, registration],
  }));
  assert.ok(observers[1].disposed);
  client.request("client/registerCapability", { registrations: [registration] });
  client.dispose();
  assert.ok(observers[2].disposed);
}

async function testExtensionModuleLoadsWithStubVscode() {
  const { LspClient } = require(path.join(EXT_ROOT, "src", "lsp_client.js"));
  const shown = [];
  const output = [];
  const registration = () => ({ dispose() {} });
  const origLoad = Module._load;
  Module._load = function patchedLoad(request, parent, isMain) {
    if (request === "vscode") {
      return {
        StatusBarAlignment: { Left: 1, Right: 2 },
        DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
        DocumentHighlightKind: { Text: 0, Read: 1, Write: 2 },
        FoldingRangeKind: { Comment: 1, Imports: 2, Region: 3 },
        CompletionItemKind: { Text: 0 },
        SymbolKind: { File: 0, Variable: 12 },
        window: {
          createOutputChannel: () => ({ appendLine: (line) => output.push(line) }),
          createStatusBarItem: () => ({ show() {} }),
          showErrorMessage: (text) => shown.push(["error", text]),
          showWarningMessage: (text) => shown.push(["warning", text]),
          showInformationMessage: (text) => shown.push(["info", text]),
        },
        commands: { registerCommand: registration },
        languages: new Proxy({}, { get: () => registration }),
        SemanticTokensLegend: class {},
        workspace: {
          textDocuments: [],
          onDidOpenTextDocument: registration,
          onDidChangeTextDocument: registration,
          onDidSaveTextDocument: registration,
          onDidCloseTextDocument: registration,
          onDidChangeWorkspaceFolders: registration,
          onDidChangeConfiguration: registration,
          createFileSystemWatcher: () => ({ onDidCreate() {}, onDidChange() {}, onDidDelete() {} }),
          workspaceFolders: [
            {
              uri: { fsPath: REPO_ROOT, toString: () => pathToFileURL(REPO_ROOT).toString() },
              name: "luna",
            },
          ],
          getConfiguration: () => ({ get: (k, def) => k === "anar.path" ? process.execPath : def }),
        },
      };
    }
    return origLoad.call(this, request, parent, isMain);
  };

  try {
    const ext = require(path.join(EXT_ROOT, "src", "extension.js"));
    assert.strictEqual(typeof ext.activate, "function");
    assert.strictEqual(typeof ext.deactivate, "function");

    // Activate the real extension, replacing only the process handshake.
    // A second URI for one physical buffer is rejected by a notification.
    let client;
    const initialize = LspClient.prototype.initialize;
    LspClient.prototype.initialize = async function () {
      client = this;
      return { capabilities: {} };
    };
    const notify = (params) => client.emit("notification:window/showMessage", params);
    const warning = "Luna is already editing file:///tmp/示例.fl";
    try {
      await ext.activate({ extensionPath: EXT_ROOT, subscriptions: [] });
      notify({ type: 2, message: warning });
      notify({ type: 1, message: "failed" });
      notify({ type: 3, message: "ready" });
      notify({ type: 4, message: "trace only" });
      notify(null);
      notify({ type: 2, message: 42 });
      notify({ type: 2, message: " " });
    } finally {
      LspClient.prototype.initialize = initialize;
      await ext.deactivate();
    }
    notify({ type: 2, message: "late warning" });
    assert.deepStrictEqual(shown, [["warning", warning], ["error", "failed"], ["info", "ready"]]);
    assert.ok(output.some((line) => line.includes("trace only")));

    assert.deepStrictEqual(
      ext.serverArguments("/tmp/library path", ["--trace", "", null]),
      ["lsp", "--stdio", "--sysroot", "/tmp/library path", "--trace"]
    );
    assert.deepStrictEqual(
      ext.serverArguments("/tmp/library", [], true),
      ["lsp", "--stdio", "--sysroot", "/tmp/library", "--ignore-resolve-errors"]
    );
    assert.deepStrictEqual(
      ext.serverArguments("/tmp/library", [], true, true),
      ["serve", "lsp", "--stdio", "--sysroot", "/tmp/library", "-Z", "lsp-ignore-resolve-errors"]
    );
    const sysroot = ext.resolveSysroot(EXT_ROOT, "");
    assert.strictEqual(sysroot, path.join(REPO_ROOT, "library"));

    // Client-side name-resolution error filter tests
    assert.strictEqual(ext.isNameResolutionDiagnostic({ code: "E4005" }), true);
    assert.strictEqual(ext.isNameResolutionDiagnostic({ code: "E4008" }), true);
    assert.strictEqual(ext.isNameResolutionDiagnostic({ code: "E2001" }), false);
    assert.strictEqual(ext.isNameResolutionDiagnostic({ code: "E5001" }), false);
    assert.strictEqual(ext.isNameResolutionDiagnostic({ code: "W4001" }), false);
    assert.strictEqual(ext.isNameResolutionDiagnostic({}), false);

    const sampleDiags = [
      { code: "E4005", message: "cannot find x" },
      { code: "E2007", message: "syntax error" },
      { code: "E4008", message: "unresolved import" },
    ];
    assert.strictEqual(ext.filterLspDiagnostics(sampleDiags, false).length, 3);
    const filtered = ext.filterLspDiagnostics(sampleDiags, true);
    assert.strictEqual(filtered.length, 1);
    assert.strictEqual(filtered[0].code, "E2007");

    // Legacy standalone `anar` binary detection & fallback to `luna` discovery
    assert.strictEqual(ext.isLegacyAnarBinary("/home/fin/.local/bin/anar"), true);
    assert.strictEqual(ext.isLegacyAnarBinary("C:\\tools\\anar.exe"), true);
    assert.strictEqual(ext.isLegacyAnarBinary("/usr/local/bin/luna"), false);
    assert.strictEqual(ext.isLegacyAnarBinary(""), false);

    const tmpBinDir = fs.mkdtempSync(path.join(os.tmpdir(), "flurry-legacy-anar-"));
    try {
      const fakeAnar = path.join(tmpBinDir, "anar");
      const fakeSiblingLuna = path.join(tmpBinDir, "luna");
      fs.writeFileSync(fakeAnar, "#!/bin/sh\nexit 2\n", { mode: 0o755 });
      fs.writeFileSync(fakeSiblingLuna, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
      assert.strictEqual(
        ext.resolveLunaBinary(EXT_ROOT, fakeAnar, sysroot),
        fakeSiblingLuna,
        "legacy anar path must prefer sibling luna executable when present"
      );
      fs.unlinkSync(fakeSiblingLuna);
      const fallback = ext.resolveLunaBinary(EXT_ROOT, fakeAnar, sysroot);
      if (fallback !== null) {
        assert.strictEqual(
          ext.isLegacyAnarBinary(fallback),
          false,
          `legacy anar path must never resolve back to anar (got ${fallback})`
        );
      }
    } finally {
      fs.rmSync(tmpBinDir, { recursive: true, force: true });
    }
  } finally {
    Module._load = origLoad;
  }
}

function findRealLunaBinary() {
  if (process.env.LUNA_BIN) {
    const explicit = path.resolve(process.env.LUNA_BIN);
    fs.accessSync(explicit, fs.constants.X_OK);
    return explicit;
  }
  const candidates = [
    path.join(REPO_ROOT, "target", "cargo", "release", "luna"),
    path.join(REPO_ROOT, "target", "release", "luna"),
    path.join(REPO_ROOT, "target", "cargo", "debug", "luna"),
    path.join(REPO_ROOT, "target", "debug", "luna"),
    "/tmp/luna-dev-002/target/release/luna",
    "/tmp/luna-dev-002/target/debug/luna",
  ].filter(Boolean);

  for (const candidate of candidates) {
    try {
      fs.accessSync(candidate, fs.constants.X_OK);
      return candidate;
    } catch (_) {
      // continue
    }
  }
  return null;
}

async function testLiveLunaRoundtripIfAvailable() {
  const lunaBin = findRealLunaBinary();
  if (!lunaBin) {
    console.log(
      "[smoke_test] real `luna` binary not found in target cache; skipping live binary check"
    );
    return;
  }

  console.log(`[smoke_test] testing live luna lsp: ${lunaBin}`);
  const { LspClient } = require(path.join(EXT_ROOT, "src", "lsp_client.js"));
  const { launchArguments } = require(path.join(EXT_ROOT, "src", "extension.js"));
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "vscode-flurry-smoke-"));
  const filePath = path.join(tmpDir, "main.fl");
  const unformatted = "--- Compute square.\npub fn   square(x: i32) -> i32 {\n    x * x\n}\n";
  fs.writeFileSync(filePath, unformatted, "utf8");
  const fileUri = pathToFileURL(filePath).toString();

  const client = new LspClient({
    command: lunaBin,
    args: await launchArguments(lunaBin, tmpDir, path.join(REPO_ROOT, "library"), []),
    cwd: tmpDir,
    logger: (line) => console.error(line),
  });

  const waitForDiag = (expectedUri) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error(`timed out waiting for diagnostics on ${expectedUri}`)),
        10000
      );
      const handler = (params) => {
        if (params && params.uri === expectedUri) {
          clearTimeout(timer);
          client.off("notification:textDocument/publishDiagnostics", handler);
          resolve(params);
        }
      };
      client.on("notification:textDocument/publishDiagnostics", handler);
    });

  try {
    const init = await client.initialize({
      processId: process.pid,
      rootUri: pathToFileURL(tmpDir).toString(),
      capabilities: {},
    });
    assert.strictEqual(init.serverInfo.name, "luna");

    const diagPromise = waitForDiag(fileUri);
    client.sendNotification("textDocument/didOpen", {
      textDocument: {
        uri: fileUri,
        languageId: "flurry",
        version: 1,
        text: unformatted,
      },
    });

    const diag = await diagPromise;
    assert.strictEqual(diag.diagnostics.length, 0);

    const symbols = await client.sendRequest("textDocument/documentSymbol", {
      textDocument: { uri: fileUri },
    });
    assert.ok(Array.isArray(symbols) && symbols.some((s) => s.name === "square"));

    // Rapid burst of 20 didChanges followed immediately by textDocument/formatting must respond fast!
    const tBurst = Date.now();
    for (let v = 2; v <= 21; v++) {
      client.sendNotification("textDocument/didChange", {
        textDocument: { uri: fileUri, version: v },
        contentChanges: [
          {
            text: `--- Compute square.\npub fn   square(x: i32) -> i32 {\n    x * x + ${v}\n}\n`,
          },
        ],
      });
    }
    const edits = await client.sendRequest(
      "textDocument/formatting",
      {
        textDocument: { uri: fileUri },
        options: { tabSize: 4, insertSpaces: true },
      },
      undefined,
      3000
    );
    const burstMs = Date.now() - tBurst;
    assert.ok(Array.isArray(edits) && edits.length === 1);
    assert.ok(edits[0].newText.includes("pub fn square(x: i32) -> i32"));
    assert.ok(edits[0].newText.includes("x * x + 21"));
    assert.ok(
      burstMs < 1500,
      `format-on-save after 20 rapid didChanges took ${burstMs}ms (expected non-blocking fast path < 1500ms)`
    );

    // Live toggle of ignoreNameResolutionErrors: unresolved name should appear then vanish!
    const unresolvedText = "pub fn broken_ref() -> i32 {\n    does_not_exist + 1\n}\n";
    const diagUnresolvedPromise = waitForDiag(fileUri);
    client.sendNotification("textDocument/didChange", {
      textDocument: { uri: fileUri, version: 22 },
      contentChanges: [{ text: unresolvedText }],
    });
    const diagUnresolved = await diagUnresolvedPromise;
    assert.ok(
      diagUnresolved.diagnostics.some((d) => d.code === "E4005"),
      `expected E4005 before ignoring: ${JSON.stringify(diagUnresolved.diagnostics)}`
    );

    const diagIgnoredPromise = waitForDiag(fileUri);
    client.sendNotification("workspace/didChangeConfiguration", {
      settings: {
        flurry: {
          diagnostics: { ignoreNameResolutionErrors: true },
        },
      },
    });
    const diagIgnored = await diagIgnoredPromise;
    assert.strictEqual(
      diagIgnored.diagnostics.length,
      0,
      `expected E4005 suppressed after ignoreNameResolutionErrors=true: ${JSON.stringify(diagIgnored.diagnostics)}`
    );

    const filtered = await client.sendRequest("textDocument/diagnostic", {
      textDocument: { uri: fileUri },
    });
    assert.deepStrictEqual(filtered.items, [], "pull and push must use the same filter");

    const restoredPromise = waitForDiag(fileUri);
    client.sendNotification("workspace/didChangeConfiguration", {
      settings: { flurry: { diagnostics: { ignoreNameResolutionErrors: false } } },
    });
    const restored = await restoredPromise;
    assert.ok(
      restored.diagnostics.some((d) => d.code === "E4005"),
      "disabling the display filter must restore errors without changing the buffer"
    );

    console.log(
      `[smoke_test] verified live LspClient <-> luna lsp (${lunaBin}) round-trip (20x didChange + format in ${burstMs}ms)`
    );
  } finally {
    await client.stop();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function main() {
  verifyStaticAssets();
  testEditorEvents();
  testWatcherRegistrations();
  await require("./edit_snapshots")();
  await testExtensionModuleLoadsWithStubVscode();
  await testChunkedMockJsonRpcAndCancellation();
  await testLiveLunaRoundtripIfAvailable();
  console.log("[smoke_test] all checks passed");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});

#!/usr/bin/env node
"use strict";

const assert = require("assert");
const fs = require("fs");
const Module = require("module");
const os = require("os");
const path = require("path");
const { pathToFileURL } = require("url");

const EXT_ROOT = path.resolve(__dirname, "..");
const rpc = require(path.join(EXT_ROOT, "src", "lsp_client.js"));

function frameMessage(obj) {
  const body = Buffer.from(JSON.stringify(obj), "utf8");
  const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii");
  return Buffer.concat([header, body]);
}

function feedChunks(client, buffer, chunkSizes) {
  let offset = 0;
  let idx = 0;
  while (offset < buffer.length) {
    const size = Array.isArray(chunkSizes)
      ? chunkSizes[Math.min(idx++, chunkSizes.length - 1)]
      : chunkSizes;
    const end = Math.min(buffer.length, offset + size);
    client._onStdoutData(buffer.subarray(offset, end));
    offset = end;
  }
}

function testChunkedFramingSizesAndBackToBack() {
  const tokens = 50000;
  const payload = {
    jsonrpc: "2.0",
    id: 7,
    result: { data: Array.from({ length: tokens * 5 }, (_, i) => i % 19) },
  };
  const frame = frameMessage(payload);

  for (const chunkSize of [65536, 8192, 4096]) {
    const client = new rpc.LspClient({});
    const received = [];
    client._dispatchMessage = (msg) => received.push(msg);
    feedChunks(client, frame, chunkSize);
    assert.strictEqual(received.length, 1, `chunkSize=${chunkSize}`);
    assert.strictEqual(received[0].id, 7);
    assert.strictEqual(received[0].result.data.length, tokens * 5);
    assert.strictEqual(client._bufferedBytes, 0);
    assert.strictEqual(client._chunks.length, 0);
    assert.strictEqual(client._expectedBodyBytes, null);
  }

  // Back-to-back large messages across awkward prime chunk sizes
  const second = { jsonrpc: "2.0", id: 8, result: { data: [1, 2, 3, 4, 5] } };
  const combined = Buffer.concat([frame, frameMessage(second)]);
  const client = new rpc.LspClient({});
  const received = [];
  client._dispatchMessage = (msg) => received.push(msg);
  feedChunks(client, combined, 4093);
  assert.strictEqual(received.length, 2);
  assert.strictEqual(received[0].id, 7);
  assert.strictEqual(received[1].id, 8);
  assert.deepStrictEqual(received[1].result.data, [1, 2, 3, 4, 5]);
  assert.strictEqual(client._bufferedBytes, 0);
}

function testOneByteAndSplitHeaderDelimiter() {
  const msg1 = { jsonrpc: "2.0", id: 1, result: { label: "split-header" } };
  const body1 = Buffer.from(JSON.stringify(msg1), "utf8");
  const rawWithExtraHeader = Buffer.concat([
    Buffer.from(
      `Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: ${body1.length}\r\n\r\n`,
      "ascii"
    ),
    body1,
  ]);

  // 1-byte at a time splits every byte of header, \r\n\r\n, and body
  const client1 = new rpc.LspClient({});
  const out1 = [];
  client1._dispatchMessage = (m) => out1.push(m);
  feedChunks(client1, rawWithExtraHeader, 1);
  assert.deepStrictEqual(out1, [msg1]);
  assert.strictEqual(client1._bufferedBytes, 0);

  // Split \r\n\r\n at every possible boundary across two chunks
  const frame = frameMessage(msg1);
  const delimPos = frame.indexOf("\r\n\r\n");
  for (let split = delimPos; split <= delimPos + 4; split++) {
    const client = new rpc.LspClient({});
    const out = [];
    client._dispatchMessage = (m) => out.push(m);
    client._onStdoutData(frame.subarray(0, split));
    client._onStdoutData(frame.subarray(split));
    assert.deepStrictEqual(out, [msg1], `delimiter split at ${split}`);
    assert.strictEqual(client._bufferedBytes, 0);
  }

  // Repeated CR before delimiter (`\r\r\n\r\n`) split across chunks
  const tricky = Buffer.concat([
    Buffer.from(`Content-Length: ${body1.length}\r\r\n\r\n`, "ascii"),
    body1,
  ]);
  const clientTricky = new rpc.LspClient({});
  const outTricky = [];
  clientTricky._dispatchMessage = (m) => outTricky.push(m);
  feedChunks(clientTricky, tricky, 1);
  assert.deepStrictEqual(outTricky, [msg1]);
}

function testMultiMessageSingleChunkAndPartialTrailing() {
  const messages = [];
  const frames = [];
  for (let i = 0; i < 10; i++) {
    const m = { jsonrpc: "2.0", id: i + 1, result: { index: i, text: `msg-${i}` } };
    messages.push(m);
    frames.push(frameMessage(m));
  }
  const trailing = { jsonrpc: "2.0", id: 11, result: { trailing: true } };
  const trailingFrame = frameMessage(trailing);
  const cut = Math.floor(trailingFrame.length / 2);

  const client = new rpc.LspClient({});
  const received = [];
  client._dispatchMessage = (m) => received.push(m);

  // 10 complete frames + half of 11th in a single chunk
  client._onStdoutData(Buffer.concat([...frames, trailingFrame.subarray(0, cut)]));
  assert.deepStrictEqual(received, messages);
  assert.ok(client._bufferedBytes > 0);

  // Empty chunk should be a safe no-op
  client._onStdoutData(Buffer.alloc(0));
  assert.strictEqual(received.length, 10);

  // Finish 11th frame
  client._onStdoutData(trailingFrame.subarray(cut));
  assert.strictEqual(received.length, 11);
  assert.deepStrictEqual(received[10], trailing);
  assert.strictEqual(client._bufferedBytes, 0);
}

function testUtf8MultiByteSplitAcrossChunks() {
  const text = "中文诊断信息 🚀🎉🔥 café naïve Ω≈ç√";
  const msg = { jsonrpc: "2.0", id: 42, result: { text } };
  const frame = frameMessage(msg);

  // Split at EVERY byte offset in the entire frame (including inside 3-byte CJK & 4-byte emoji)
  for (let split = 1; split < frame.length; split++) {
    const client = new rpc.LspClient({});
    const out = [];
    client._dispatchMessage = (m) => out.push(m);
    client._onStdoutData(frame.subarray(0, split));
    client._onStdoutData(frame.subarray(split));
    assert.strictEqual(out.length, 1, `split=${split}`);
    assert.strictEqual(out[0].result.text, text, `UTF-8 corruption at split=${split}`);
    assert.ok(!out[0].result.text.includes("\uFFFD"));
  }

  // Also 1-byte streaming of multi-byte UTF-8
  const client1 = new rpc.LspClient({});
  const out1 = [];
  client1._dispatchMessage = (m) => out1.push(m);
  feedChunks(client1, frame, 1);
  assert.strictEqual(out1.length, 1);
  assert.strictEqual(out1[0].result.text, text);
}

function testInvalidHeadersAndJsonRecovery() {
  const logs = [];
  const client = new rpc.LspClient({ logger: (line) => logs.push(line) });
  const received = [];
  client._dispatchMessage = (m) => received.push(m);

  const valid = { jsonrpc: "2.0", id: 99, result: "ok" };
  const badHeader = Buffer.from("X-Not-Length: 12\r\n\r\n", "ascii");
  const badLenHeader = Buffer.from("Content-Length: 12abc\r\n\r\n", "ascii");
  const badJsonBody = Buffer.from("{not-json", "utf8");
  const badJsonFrame = Buffer.concat([
    Buffer.from(`Content-Length: ${badJsonBody.length}\r\n\r\n`, "ascii"),
    badJsonBody,
  ]);
  const stream = Buffer.concat([badHeader, badLenHeader, badJsonFrame, frameMessage(valid)]);

  feedChunks(client, stream, 7);
  assert.deepStrictEqual(received, [valid]);
  assert.ok(logs.some((l) => l.includes("invalid LSP header")));
  assert.ok(logs.some((l) => l.includes("invalid JSON payload")));
  assert.strictEqual(rpc.parseContentLength("Content-Length: 12abc"), null);
  assert.strictEqual(rpc.parseContentLength("Content-Length: -5"), null);
  assert.strictEqual(rpc.parseContentLength("Content-Length: 0"), 0);
}

async function testRequestLatencyTimelineLogging() {
  const logs = [];
  const mockServerScript = `
    let buf = Buffer.alloc(0);
    function send(obj) {
      const body = Buffer.from(JSON.stringify(obj), "utf8");
      const hdr = Buffer.from("Content-Length: " + body.length + "\\r\\n\\r\\n", "ascii");
      process.stdout.write(Buffer.concat([hdr, body]));
    }
    process.stdin.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (true) {
        const idx = buf.indexOf("\\r\\n\\r\\n");
        if (idx === -1) return;
        const m = /content-length:\\s*(\\d+)/i.exec(buf.subarray(0, idx).toString("ascii"));
        const len = Number(m[1]);
        if (buf.length < idx + 4 + len) return;
        const msg = JSON.parse(buf.subarray(idx + 4, idx + 4 + len).toString("utf8"));
        buf = buf.subarray(idx + 4 + len);
        if (msg.method === "initialize") {
          send({ jsonrpc: "2.0", id: msg.id, result: { capabilities: {} } });
        } else if (msg.method === "slow/first") {
          setTimeout(() => send({ jsonrpc: "2.0", id: msg.id, result: 1 }), 25);
        } else if (msg.method === "fast/second") {
          setTimeout(() => send({ jsonrpc: "2.0", id: msg.id, result: 2 }), 35);
        } else if (msg.method === "shutdown") {
          send({ jsonrpc: "2.0", id: msg.id, result: null });
        } else if (msg.method === "exit") {
          process.exit(0);
        }
      }
    });
  `;
  const client = new rpc.LspClient({
    command: process.execPath,
    args: ["-e", mockServerScript],
    logger: (line) => logs.push(line),
  });
  try {
    await client.initialize({ processId: process.pid, rootUri: null, capabilities: {} });
    const p1 = client.sendRequest("slow/first", {});
    const p2 = client.sendRequest("fast/second", {});
    assert.deepStrictEqual(await Promise.all([p1, p2]), [1, 2]);
  } finally {
    await client.stop();
  }
  assert.ok(logs.some((l) => /^\[lsp\] initialize #1 queued=\d+\.\d+ms elapsed=\d+\.\d+ms status=ok$/.test(l)));
  const secondLog = logs.find((l) => l.includes("[lsp] fast/second #3"));
  assert.ok(secondLog, `expected fast/second timing log in ${JSON.stringify(logs)}`);
  const m = /queued=(\d+\.\d+)ms elapsed=(\d+\.\d+)ms/.exec(secondLog);
  assert.ok(m, `unexpected timeline format: ${secondLog}`);
  assert.ok(Number(m[1]) >= 10, `expected queued time behind slow/first >= 10ms, got ${secondLog}`);
}

function createRichVscodeStub() {
  const registered = {};
  const output = [];
  const disposable = () => ({ dispose() {} });

  class Position {
    constructor(line, character) {
      this.line = line;
      this.character = character;
    }
  }
  class Range {
    constructor(start, end) {
      this.start = start;
      this.end = end;
    }
  }
  class Location {
    constructor(uri, range) {
      this.uri = uri;
      this.range = range;
    }
  }
  class MarkdownString {
    constructor(value = "") {
      this.value = value;
      this.isTrusted = false;
    }
    appendCodeblock(value, language = "") {
      this.value += `\`\`\`${language}\n${value}\n\`\`\``;
      return this;
    }
  }
  class Hover {
    constructor(contents, range) {
      this.contents = contents;
      this.range = range;
    }
  }
  class InlayHintLabelPart {
    constructor(value) {
      this.value = value;
    }
  }
  class InlayHint {
    constructor(position, label, kind) {
      this.position = position;
      this.label = label;
      this.kind = kind;
    }
  }
  class CodeActionKind {
    constructor(value) {
      this.value = value;
    }
    append(part) {
      return new CodeActionKind(this.value ? `${this.value}.${part}` : part);
    }
  }
  CodeActionKind.Empty = new CodeActionKind("");
  CodeActionKind.QuickFix = new CodeActionKind("quickfix");
  CodeActionKind.Refactor = new CodeActionKind("refactor");
  CodeActionKind.RefactorExtract = new CodeActionKind("refactor.extract");
  CodeActionKind.RefactorInline = new CodeActionKind("refactor.inline");
  CodeActionKind.RefactorRewrite = new CodeActionKind("refactor.rewrite");
  CodeActionKind.Source = new CodeActionKind("source");
  CodeActionKind.SourceOrganizeImports = new CodeActionKind("source.organizeImports");
  CodeActionKind.SourceFixAll = new CodeActionKind("source.fixAll");

  class CodeAction {
    constructor(title, kind) {
      this.title = title;
      this.kind = kind;
    }
  }
  class WorkspaceEdit {
    constructor() {
      this.ops = [];
    }
    replace(uri, range, newText) {
      this.ops.push({ type: "replace", uri, range, newText });
    }
    createFile(uri, options) {
      this.ops.push({ type: "createFile", uri, options });
    }
    renameFile(oldUri, newUri, options) {
      this.ops.push({ type: "renameFile", oldUri, newUri, options });
    }
    deleteFile(uri, options) {
      this.ops.push({ type: "deleteFile", uri, options });
    }
  }
  class SelectionRange {
    constructor(range, parent) {
      this.range = range;
      this.parent = parent;
    }
  }
  class CallHierarchyItem {
    constructor(kind, name, detail, uri, range, selectionRange) {
      this.kind = kind;
      this.name = name;
      this.detail = detail;
      this.uri = uri;
      this.range = range;
      this.selectionRange = selectionRange;
    }
  }
  class CallHierarchyIncomingCall {
    constructor(from, fromRanges) {
      this.from = from;
      this.fromRanges = fromRanges;
    }
  }
  class CallHierarchyOutgoingCall {
    constructor(to, fromRanges) {
      this.to = to;
      this.fromRanges = fromRanges;
    }
  }
  class Diagnostic {
    constructor(range, message, severity) {
      this.range = range;
      this.message = message;
      this.severity = severity;
    }
  }
  class SignatureHelp {}
  class SignatureInformation {
    constructor(label, documentation) {
      this.label = label;
      this.documentation = documentation;
      this.parameters = [];
    }
  }
  class ParameterInformation {
    constructor(label, documentation) {
      this.label = label;
      this.documentation = documentation;
    }
  }
  class SemanticTokensLegend {
    constructor(tokenTypes, tokenModifiers) {
      this.tokenTypes = tokenTypes;
      this.tokenModifiers = tokenModifiers;
    }
  }
  class SemanticTokens {
    constructor(data, resultId) {
      this.data = data;
      this.resultId = resultId;
    }
  }

  const docs = [];
  const settings = {};
  const vscode = {
    Position,
    Range,
    Location,
    MarkdownString,
    Hover,
    InlayHint,
    InlayHintLabelPart,
    InlayHintKind: { Type: 1, Parameter: 2 },
    CodeAction,
    CodeActionKind,
    WorkspaceEdit,
    SelectionRange,
    CallHierarchyItem,
    CallHierarchyIncomingCall,
    CallHierarchyOutgoingCall,
    Diagnostic,
    SignatureHelp,
    SignatureInformation,
    ParameterInformation,
    SemanticTokensLegend,
    SemanticTokens,
    TextEdit: { replace: (range, newText) => ({ range, newText }) },
    Uri: { parse: (u) => ({ _raw: u, toString: () => u }) },
    StatusBarAlignment: { Left: 1, Right: 2 },
    DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
    DocumentHighlightKind: { Text: 0, Read: 1, Write: 2 },
    FoldingRangeKind: { Comment: 1, Imports: 2, Region: 3 },
    CompletionItemKind: { Text: 0 },
    SymbolKind: { File: 0, Module: 1, Function: 11, Variable: 12, Struct: 22 },
    window: {
      createOutputChannel: () => ({ appendLine: (line) => output.push(line) }),
      createStatusBarItem: () => ({ show() {} }),
      showErrorMessage() {},
      showWarningMessage() {},
      showInformationMessage() {},
    },
    commands: { registerCommand: disposable },
    languages: new Proxy(
      {
        createDiagnosticCollection: () => ({ set() {}, delete() {}, clear() {} }),
        registerTypeDefinitionProvider: (_sel, p) => {
          registered.typeDefinition = p;
          return disposable();
        },
        registerImplementationProvider: (_sel, p) => {
          registered.implementation = p;
          return disposable();
        },
        registerInlayHintsProvider: (_sel, p) => {
          registered.inlayHints = p;
          return disposable();
        },
        registerCodeActionsProvider: (_sel, p, meta) => {
          registered.codeActions = p;
          registered.codeActionsMeta = meta;
          return disposable();
        },
        registerSelectionRangeProvider: (_sel, p) => {
          registered.selectionRange = p;
          return disposable();
        },
        registerCallHierarchyProvider: (_sel, p) => {
          registered.callHierarchy = p;
          return disposable();
        },
        registerHoverProvider: (_sel, p) => {
          registered.hover = p;
          return disposable();
        },
        registerSignatureHelpProvider: (_sel, p, ...triggers) => {
          registered.signatureHelp = p;
          registered.signatureHelpTriggers = triggers;
          return disposable();
        },
        registerDocumentSemanticTokensProvider: (_sel, p, legend) => {
          registered.semanticTokensFull = { provider: p, legend };
          return disposable();
        },
        registerDocumentRangeSemanticTokensProvider: (_sel, p, legend) => {
          registered.semanticTokensRange = { provider: p, legend };
          return disposable();
        },
      },
      { get: (target, name) => target[name] || disposable }
    ),
    workspace: {
      textDocuments: docs,
      workspaceFolders: [],
      onDidOpenTextDocument: disposable,
      onDidChangeTextDocument: disposable,
      onDidSaveTextDocument: disposable,
      onDidCloseTextDocument: disposable,
      onDidChangeWorkspaceFolders: disposable,
      onDidChangeConfiguration: disposable,
      createFileSystemWatcher: () => ({
        onDidCreate() {},
        onDidChange() {},
        onDidDelete() {},
        dispose() {},
      }),
      getConfiguration: () => ({ get: (k, def) => (k in settings ? settings[k] : def) }),
    },
  };
  return { vscode, registered, output, docs, settings };
}

function loadExtensionWithStubs(vscode, LspClientClass) {
  const extPath = require.resolve(path.join(EXT_ROOT, "src", "extension.js"));
  const cached = require.cache[extPath];
  const origLoad = Module._load;
  delete require.cache[extPath];
  Module._load = function (request, parent, isMain) {
    if (parent && parent.filename === extPath) {
      if (request === "vscode") return vscode;
      if (request === "./lsp_client" && LspClientClass) {
        return { ...rpc, LspClient: LspClientClass };
      }
    }
    return origLoad.call(this, request, parent, isMain);
  };
  try {
    return require(extPath);
  } finally {
    Module._load = origLoad;
    if (cached) require.cache[extPath] = cached;
    else delete require.cache[extPath];
  }
}

async function testLunaBinaryResolutionAndMissingError() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "flurry-release-resolve-"));
  const homeDir = path.join(root, "home");
  const binDir = path.join(root, "path-bin");
  const suffix = process.platform === "win32" ? ".exe" : "";
  const makeBin = (fullPath) => {
    fs.mkdirSync(path.dirname(fullPath), { recursive: true });
    fs.writeFileSync(fullPath, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    return fullPath;
  };
  try {
    const { vscode } = createRichVscodeStub();
    vscode.workspace.workspaceFolders = [{ uri: { fsPath: root } }];
    const ext = loadExtensionWithStubs(vscode);

    // Dev-only workspace build artifacts and library/ must NOT be auto-discovered.
    makeBin(path.join(root, "target", "debug", "luna" + suffix));
    makeBin(path.join(root, "target", "release", "luna" + suffix));
    makeBin(path.join(root, "target", "cargo", "release", "luna" + suffix));
    makeBin(path.join(root, "target", "stage1", "luna" + suffix));
    makeBin(path.join(root, "target", "bootstrap-new", "stage1" + suffix));
    fs.mkdirSync(path.join(root, "library", "builtin"), { recursive: true });
    fs.mkdirSync(path.join(root, "library", "meta"), { recursive: true });

    const emptyEnv = { PATH: "" };
    assert.strictEqual(
      ext.resolveLunaBinary("", { env: emptyEnv, workspaceFolder: root, homeDir }),
      null,
      "must not discover dev target/ binaries when unconfigured and not in PATH"
    );
    assert.strictEqual(
      ext.resolveSysroot("", { workspaceFolder: root, homeDir }),
      null,
      "must not auto-discover workspace library/ sysroot when unconfigured"
    );

    // Standard PATH resolution
    const pathLuna = makeBin(path.join(binDir, "luna" + suffix));
    const pathEnv = { PATH: binDir };
    assert.strictEqual(
      ext.resolveLunaBinary("", { env: pathEnv, workspaceFolder: root, homeDir }),
      pathLuna
    );

    // Optional LUNA_BIN override takes precedence over PATH
    const envLuna = makeBin(path.join(root, "env-luna", "luna" + suffix));
    assert.strictEqual(
      ext.resolveLunaBinary("", { env: { PATH: binDir, LUNA_BIN: envLuna }, workspaceFolder: root, homeDir }),
      envLuna
    );
    // Invalid LUNA_BIN returns null rather than silently falling back
    assert.strictEqual(
      ext.resolveLunaBinary("", {
        env: { PATH: binDir, LUNA_BIN: path.join(root, "missing-env-luna") },
        workspaceFolder: root,
        homeDir,
      }),
      null
    );

    // Explicit setting takes precedence over LUNA_BIN and PATH, with ~ and ${workspaceFolder} expansion
    const homeLuna = makeBin(path.join(homeDir, "bin", "luna" + suffix));
    assert.strictEqual(
      ext.resolveLunaBinary("~/bin/luna" + suffix, {
        env: { PATH: binDir, LUNA_BIN: envLuna },
        workspaceFolder: root,
        homeDir,
      }),
      homeLuna
    );

    const wsLuna = makeBin(path.join(root, "custom", "luna" + suffix));
    assert.strictEqual(
      ext.resolveLunaBinary("${workspaceFolder}/custom/luna" + suffix, {
        env: { PATH: binDir, LUNA_BIN: envLuna },
        workspaceFolder: root,
        homeDir,
      }),
      wsLuna
    );

    // Bare command name in explicit setting resolves via PATH
    assert.strictEqual(
      ext.resolveLunaBinary("luna", { env: pathEnv, workspaceFolder: root, homeDir }),
      pathLuna
    );

    // Missing explicit setting returns null (does not silently fall back to PATH)
    assert.strictEqual(
      ext.resolveLunaBinary(path.join(root, "missing-luna"), { env: pathEnv, workspaceFolder: root, homeDir }),
      null
    );

    // Explicit sysroot supports ~ and ${workspaceFolder} expansion
    assert.strictEqual(
      ext.resolveSysroot("~/flurry-sysroot", { workspaceFolder: root, homeDir }),
      path.join(homeDir, "flurry-sysroot")
    );
    assert.strictEqual(
      ext.resolveSysroot("${workspaceFolder}/library", { workspaceFolder: root, homeDir }),
      path.join(root, "library")
    );

    // Missing luna during activation shows an error message with an "Open Settings" action
    const { vscode: vscodeMissing, settings: missingSettings } = createRichVscodeStub();
    missingSettings["anar.path"] = path.join(root, "definitely-missing-luna");
    const errorCalls = [];
    const executedCommands = [];
    vscodeMissing.window.showErrorMessage = (msg, ...actions) => {
      errorCalls.push({ msg, actions });
      return Promise.resolve("Open Settings");
    };
    vscodeMissing.commands.executeCommand = (cmd, ...args) => {
      executedCommands.push({ cmd, args });
    };
    const extMissing = loadExtensionWithStubs(vscodeMissing);
    try {
      await extMissing.activate({ extensionPath: EXT_ROOT, subscriptions: [] });
      await new Promise((r) => setImmediate(r));
      assert.strictEqual(errorCalls.length, 1);
      assert.ok(errorCalls[0].msg.includes("flurry.anar.path"));
      assert.deepStrictEqual(errorCalls[0].actions, ["Open Settings"]);
      assert.deepStrictEqual(executedCommands, [
        { cmd: "workbench.action.openSettings", args: ["flurry.anar.path"] },
      ]);
    } finally {
      await extMissing.deactivate();
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

function testCliDetectionAndServerArguments() {
  const { vscode } = createRichVscodeStub();
  const ext = loadExtensionWithStubs(vscode);

  // Direct flavor arguments
  assert.deepStrictEqual(
    ext.serverArguments("/sys/lib", ["--cache-dir", "/tmp/c"], true, "neo"),
    ["serve", "lsp", "--stdio", "--sysroot", "/sys/lib", "-Z", "lsp-ignore-resolve-errors", "--cache-dir", "/tmp/c"]
  );
  assert.deepStrictEqual(
    ext.serverArguments("/sys/lib", ["--trace"], true, "stage0"),
    ["lsp", "--stdio", "--sysroot", "/sys/lib", "--ignore-resolve-errors", "--trace"]
  );

  // Real executable probe scripts for Neo vs Stage-0
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flurry-cli-detect-"));
  try {
    const neoBin = path.join(tmpDir, "luna-neo");
    fs.writeFileSync(
      neoBin,
      `#!/bin/sh
if [ "$1" = "serve" ] && [ "$2" = "--help" ]; then
  echo "Usage: luna serve <COMMAND>"
  echo "  lsp  Start the Language Server Protocol server"
  echo "  mcp  Start the Model Context Protocol server"
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo "luna 0.1.0-neo"
  exit 0
fi
exit 2
`,
      { mode: 0o755 }
    );

    const stage0Bin = path.join(tmpDir, "luna-stage0");
    fs.writeFileSync(
      stage0Bin,
      `#!/bin/sh
if [ "$1" = "serve" ]; then
  echo "error: unknown subcommand 'serve'" >&2
  exit 2
fi
if [ "$1" = "--help" ]; then
  echo "Commands:"
  echo "  lsp  Start LSP server"
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo "luna 0.2.1-stage0"
  exit 0
fi
exit 2
`,
      { mode: 0o755 }
    );

    const neoInfo = ext.probeCliInfo(neoBin, { noCache: true });
    assert.strictEqual(neoInfo.flavor, "neo");
    assert.strictEqual(neoInfo.version, "luna 0.1.0-neo");
    assert.deepStrictEqual(
      ext.resolveServerArguments(neoBin, "/lib", ["--jobs", "4"], true, { noCache: true }),
      ["serve", "lsp", "--stdio", "--sysroot", "/lib", "-Z", "lsp-ignore-resolve-errors", "--jobs", "4"]
    );

    const stage0Info = ext.probeCliInfo(stage0Bin, { noCache: true });
    assert.strictEqual(stage0Info.flavor, "stage0");
    assert.strictEqual(stage0Info.version, "luna 0.2.1-stage0");
    assert.deepStrictEqual(
      ext.resolveServerArguments(stage0Bin, "/lib", ["--trace"], true, { noCache: true }),
      ["lsp", "--stdio", "--sysroot", "/lib", "--ignore-resolve-errors", "--trace"]
    );

    // Fallback via root `--help` when `serve --help` returns non-zero
    const neoRootHelp = ext.probeCliInfo("/fake/neo-help", {
      spawnSyncFn(_bin, args) {
        if (args[0] === "serve") return { status: 2, stdout: "", stderr: "nope" };
        if (args[0] === "--help") return { status: 0, stdout: "Servers:\n  serve  Start resident server\n", stderr: "" };
        if (args[0] === "--version") return { status: 0, stdout: "luna 0.1.0\n", stderr: "" };
        return { status: 1, stdout: "", stderr: "" };
      },
    });
    assert.strictEqual(neoRootHelp.flavor, "neo");
    assert.strictEqual(neoRootHelp.version, "luna 0.1.0");

    // Timeout/error safely falls back to stage0 without throwing
    const timedOut = ext.probeCliInfo("/fake/hang", {
      spawnSyncFn() {
        return { status: null, stdout: "", stderr: "", error: new Error("ETIMEDOUT") };
      },
    });
    assert.strictEqual(timedOut.flavor, "stage0");
    assert.strictEqual(timedOut.version, null);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function testConvertersAndCapabilities() {
  const { vscode } = createRichVscodeStub();
  const ext = loadExtensionWithStubs(vscode);

  // Client capabilities
  const caps = ext.buildClientCapabilities();
  assert.strictEqual(caps.workspace.workspaceEdit.documentChanges, true);
  assert.ok(caps.textDocument.typeDefinition);
  assert.ok(caps.textDocument.implementation);
  assert.ok(caps.textDocument.inlayHint);
  assert.ok(caps.textDocument.codeAction.codeActionLiteralSupport.codeActionKind.valueSet.includes("quickfix"));
  assert.strictEqual(caps.textDocument.codeAction.isPreferredSupport, true);
  assert.ok(caps.textDocument.selectionRange);
  assert.ok(caps.textDocument.callHierarchy);
  assert.strictEqual(caps.textDocument.semanticTokens.requests.full, true);
  assert.strictEqual(caps.textDocument.semanticTokens.requests.range, true);
  assert.strictEqual(caps.textDocument.signatureHelp.signatureInformation.parameterInformation.labelOffsetSupport, true);

  // Hover with and without range
  const hoverWithRange = ext.fromLspHover({
    contents: { kind: "markdown", value: "```flurry\nfn foo() -> u32\n```" },
    range: { start: { line: 3, character: 4 }, end: { line: 3, character: 7 } },
  });
  assert.ok(hoverWithRange instanceof vscode.Hover);
  assert.strictEqual(hoverWithRange.contents.value, "```flurry\nfn foo() -> u32\n```");
  assert.strictEqual(hoverWithRange.contents.isTrusted, false);
  assert.deepStrictEqual(hoverWithRange.range, new vscode.Range(new vscode.Position(3, 4), new vscode.Position(3, 7)));

  const hoverMarked = ext.fromLspHover({
    contents: [{ language: "flurry", value: "let x: i32" }, "Doc line"],
  });
  assert.strictEqual(hoverMarked.contents.length, 2);
  assert.ok(hoverMarked.contents[0].value.includes("```flurry"));
  assert.strictEqual(hoverMarked.range, undefined);
  assert.strictEqual(ext.fromLspHover(null), null);

  // Location & LocationLink
  const locs = ext.fromLspLocations([
    { uri: "file:///a.fl", range: { start: { line: 1, character: 2 }, end: { line: 1, character: 5 } } },
    {
      targetUri: "file:///b.fl",
      targetRange: { start: { line: 10, character: 0 }, end: { line: 12, character: 1 } },
      targetSelectionRange: { start: { line: 10, character: 7 }, end: { line: 10, character: 11 } },
    },
  ]);
  assert.strictEqual(locs.length, 2);
  assert.strictEqual(locs[0].uri.toString(), "file:///a.fl");
  assert.strictEqual(locs[1].uri.toString(), "file:///b.fl");
  assert.strictEqual(locs[1].range.start.character, 7);

  // InlayHint (string label + label parts)
  const hintStr = ext.fromLspInlayHint({
    position: { line: 2, character: 10 },
    label: ": u32",
    kind: 1,
    paddingLeft: false,
    paddingRight: true,
    tooltip: { kind: "markdown", value: "Inferred type `u32`" },
  });
  assert.ok(hintStr instanceof vscode.InlayHint);
  assert.strictEqual(hintStr.label, ": u32");
  assert.strictEqual(hintStr.kind, vscode.InlayHintKind.Type);
  assert.strictEqual(hintStr.paddingLeft, false);
  assert.strictEqual(hintStr.paddingRight, true);
  assert.strictEqual(hintStr.tooltip.value, "Inferred type `u32`");

  const hintParts = ext.fromLspInlayHint({
    position: { line: 4, character: 8 },
    label: [
      {
        value: "alpha:",
        tooltip: "Parameter alpha",
        location: {
          uri: "file:///api.fl",
          range: { start: { line: 0, character: 15 }, end: { line: 0, character: 20 } },
        },
      },
    ],
    kind: 2,
    paddingRight: true,
  });
  assert.strictEqual(hintParts.kind, vscode.InlayHintKind.Parameter);
  assert.strictEqual(hintParts.label.length, 1);
  assert.strictEqual(hintParts.label[0].value, "alpha:");
  assert.strictEqual(hintParts.label[0].location.uri.toString(), "file:///api.fl");

  // CodeAction (Neo documentChanges quickfix + isPreferred + changes + Command)
  const neoQuickFix = ext.fromLspCodeAction({
    title: "Add missing semicolon",
    kind: "quickfix",
    isPreferred: true,
    edit: {
      documentChanges: [
        {
          textDocument: { uri: "file:///main.fl", version: 3 },
          edits: [
            {
              range: { start: { line: 5, character: 12 }, end: { line: 5, character: 12 } },
              newText: ";",
            },
          ],
        },
      ],
    },
  });
  assert.ok(neoQuickFix instanceof vscode.CodeAction);
  assert.strictEqual(neoQuickFix.title, "Add missing semicolon");
  assert.strictEqual(neoQuickFix.kind, vscode.CodeActionKind.QuickFix);
  assert.strictEqual(neoQuickFix.isPreferred, true);
  assert.strictEqual(neoQuickFix.edit.ops.length, 1);
  assert.strictEqual(neoQuickFix.edit.ops[0].uri.toString(), "file:///main.fl");
  assert.strictEqual(neoQuickFix.edit.ops[0].newText, ";");

  const legacyCmdAction = ext.fromLspCodeAction({
    title: "Run check",
    command: "flurry.check",
    arguments: ["pkg"],
  });
  assert.strictEqual(legacyCmdAction.command.command, "flurry.check");
  assert.deepStrictEqual(legacyCmdAction.command.arguments, ["pkg"]);

  // SelectionRange recursive parent chain
  const sel = ext.fromLspSelectionRange({
    range: { start: { line: 2, character: 4 }, end: { line: 2, character: 9 } },
    parent: {
      range: { start: { line: 1, character: 0 }, end: { line: 4, character: 1 } },
      parent: {
        range: { start: { line: 0, character: 0 }, end: { line: 10, character: 0 } },
      },
    },
  });
  assert.ok(sel instanceof vscode.SelectionRange);
  assert.strictEqual(sel.range.start.line, 2);
  assert.strictEqual(sel.parent.range.start.line, 1);
  assert.strictEqual(sel.parent.parent.range.start.line, 0);
  assert.strictEqual(sel.parent.parent.parent, undefined);

  // CallHierarchyItem round-trip + incoming/outgoing calls
  const rawCallItem = {
    name: "compute",
    kind: 12, // LSP Function -> VS Code Function (11)
    detail: "math.compute",
    uri: "file:///math.fl",
    range: { start: { line: 0, character: 0 }, end: { line: 3, character: 1 } },
    selectionRange: { start: { line: 0, character: 7 }, end: { line: 0, character: 14 } },
    tags: [1],
    data: { declId: 42 },
  };
  const chItem = ext.fromLspCallHierarchyItem(rawCallItem);
  assert.ok(chItem instanceof vscode.CallHierarchyItem);
  assert.strictEqual(chItem.kind, 11);
  assert.strictEqual(chItem.name, "compute");
  assert.strictEqual(chItem.detail, "math.compute");
  assert.deepStrictEqual(ext.toLspCallHierarchyItem(chItem), rawCallItem);

  const incoming = ext.fromLspCallHierarchyIncomingCall({
    from: rawCallItem,
    fromRanges: [{ start: { line: 12, character: 4 }, end: { line: 12, character: 11 } }],
  });
  assert.ok(incoming instanceof vscode.CallHierarchyIncomingCall);
  assert.strictEqual(incoming.from.name, "compute");
  assert.strictEqual(incoming.fromRanges.length, 1);

  const outgoing = ext.fromLspCallHierarchyOutgoingCall({
    to: rawCallItem,
    fromRanges: [{ start: { line: 2, character: 8 }, end: { line: 2, character: 15 } }],
  });
  assert.ok(outgoing instanceof vscode.CallHierarchyOutgoingCall);
  assert.strictEqual(outgoing.to.name, "compute");
  assert.strictEqual(outgoing.fromRanges[0].start.line, 2);
}

async function testProviderRegistrationAndDispatch() {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flurry-provider-test-"));
  const fakeNeoBin = path.join(tmpDir, "luna");
  fs.writeFileSync(
    fakeNeoBin,
    `#!/bin/sh
if [ "$1" = "serve" ] && [ "$2" = "--help" ]; then echo "serve lsp"; exit 0; fi
if [ "$1" = "--version" ]; then echo "luna 0.1.0"; exit 0; fi
exit 0
`,
    { mode: 0o755 }
  );

  try {
    const { vscode, registered, output, docs, settings } = createRichVscodeStub();
    settings["anar.path"] = fakeNeoBin;

    const requests = [];
    let advertisedCaps = {
      semanticTokensProvider: { full: true, range: true },
    };
    let lastClientArgs = null;

    class FakeClient extends rpc.LspClient {
      constructor(opts) {
        super(opts);
        lastClientArgs = opts.args;
        this._running = false;
      }
      isRunning() {
        return this._running;
      }
      async initialize() {
        this._running = true;
        return {
          capabilities: advertisedCaps,
          serverInfo: { name: "luna", version: "0.1.0" },
        };
      }
      async stop() {
        this._running = false;
      }
      sendNotification() {}
      async sendRequest(method, params) {
        requests.push({ method, params });
        switch (method) {
          case "textDocument/typeDefinition":
            return [{ uri: "file:///types.fl", range: { start: { line: 0, character: 0 }, end: { line: 0, character: 6 } } }];
          case "textDocument/implementation":
            return [{ uri: "file:///impl.fl", range: { start: { line: 6, character: 0 }, end: { line: 6, character: 4 } } }];
          case "textDocument/inlayHint":
            return [{ position: { line: 1, character: 8 }, label: ": u32", kind: 1, paddingLeft: false }];
          case "textDocument/codeAction":
            return [
              {
                title: "Fix type",
                kind: "quickfix",
                isPreferred: true,
                edit: {
                  documentChanges: [
                    {
                      textDocument: { uri: params.textDocument.uri, version: 1 },
                      edits: [{ range: params.range, newText: "u32" }],
                    },
                  ],
                },
              },
            ];
          case "textDocument/selectionRange":
            return [
              {
                range: { start: { line: 1, character: 4 }, end: { line: 1, character: 7 } },
                parent: { range: { start: { line: 0, character: 0 }, end: { line: 3, character: 1 } } },
              },
            ];
          case "textDocument/prepareCallHierarchy":
            return [
              {
                name: "main",
                kind: 12,
                uri: params.textDocument.uri,
                range: { start: { line: 0, character: 0 }, end: { line: 3, character: 1 } },
                selectionRange: { start: { line: 0, character: 7 }, end: { line: 0, character: 11 } },
              },
            ];
          case "callHierarchy/incomingCalls":
            return [{ from: params.item, fromRanges: [params.item.selectionRange] }];
          case "callHierarchy/outgoingCalls":
            return [{ to: params.item, fromRanges: [params.item.selectionRange] }];
          case "textDocument/semanticTokens/range":
            return { data: [0, 0, 3, 0, 0], resultId: "r1" };
          case "textDocument/hover":
            return {
              contents: { kind: "markdown", value: "u32" },
              range: { start: { line: 1, character: 4 }, end: { line: 1, character: 5 } },
            };
          default:
            return null;
        }
      }
    }

    const ext = loadExtensionWithStubs(vscode, FakeClient);
    try {
      await ext.activate({ extensionPath: EXT_ROOT, subscriptions: [] });

      // Neo CLI launch args + startup logging
      assert.strictEqual(lastClientArgs[0], "serve");
      assert.strictEqual(lastClientArgs[1], "lsp");
      assert.strictEqual(lastClientArgs[2], "--stdio");
      assert.ok(output.some((l) => l.includes("[startup]") && l.includes("flavor=neo") && l.includes("luna 0.1.0")));
      assert.ok(output.some((l) => l.includes("[startup] initialized") && l.includes("elapsed=")));

      // Signature help trigger characters include `<`
      assert.deepStrictEqual(registered.signatureHelpTriggers, ["(", "<", ","]);

      // Range semantic tokens registered when advertised
      assert.ok(registered.semanticTokensFull);
      assert.ok(registered.semanticTokensRange);

      const doc = {
        uri: { scheme: "file", fsPath: "/tmp/demo.fl", toString: () => "file:///tmp/demo.fl" },
        languageId: "flurry",
        version: 1,
        isClosed: false,
        getText: () => "fn main() {}",
      };
      docs.push(doc);
      const pos = new vscode.Position(1, 4);
      const range = new vscode.Range(new vscode.Position(0, 0), new vscode.Position(3, 0));

      const td = await registered.typeDefinition.provideTypeDefinition(doc, pos);
      assert.strictEqual(td[0].uri.toString(), "file:///types.fl");

      const impls = await registered.implementation.provideImplementation(doc, pos);
      assert.strictEqual(impls[0].uri.toString(), "file:///impl.fl");

      const hints = await registered.inlayHints.provideInlayHints(doc, range);
      assert.strictEqual(hints.length, 1);
      assert.strictEqual(hints[0].label, ": u32");

      const actions = await registered.codeActions.provideCodeActions(doc, range, { diagnostics: [] });
      assert.strictEqual(actions.length, 1);
      assert.strictEqual(actions[0].title, "Fix type");
      assert.strictEqual(actions[0].isPreferred, true);

      const sels = await registered.selectionRange.provideSelectionRanges(doc, [pos]);
      assert.strictEqual(sels.length, 1);
      assert.strictEqual(sels[0].parent.range.end.line, 3);

      const chItems = await registered.callHierarchy.prepareCallHierarchy(doc, pos);
      assert.strictEqual(chItems.length, 1);
      const inc = await registered.callHierarchy.provideCallHierarchyIncomingCalls(chItems[0]);
      assert.strictEqual(inc.length, 1);
      const out = await registered.callHierarchy.provideCallHierarchyOutgoingCalls(chItems[0]);
      assert.strictEqual(out.length, 1);

      const rangeToks = await registered.semanticTokensRange.provider.provideDocumentRangeSemanticTokens(doc, range);
      assert.deepStrictEqual(Array.from(rangeToks.data), [0, 0, 3, 0, 0]);
      assert.strictEqual(rangeToks.resultId, "r1");

      const hover = await registered.hover.provideHover(doc, pos);
      assert.strictEqual(hover.range.start.line, 1);
      assert.strictEqual(hover.range.end.character, 5);
    } finally {
      await ext.deactivate();
    }

    // When server does NOT advertise semanticTokensProvider.range, range provider is NOT registered
    const { vscode: vscode2, registered: reg2, settings: settings2 } = createRichVscodeStub();
    settings2["anar.path"] = fakeNeoBin;
    advertisedCaps = { semanticTokensProvider: { full: true } };
    const ext2 = loadExtensionWithStubs(vscode2, FakeClient);
    try {
      await ext2.activate({ extensionPath: EXT_ROOT, subscriptions: [] });
      assert.ok(reg2.semanticTokensFull);
      assert.strictEqual(reg2.semanticTokensRange, undefined);
    } finally {
      await ext2.deactivate();
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function runAll() {
  testChunkedFramingSizesAndBackToBack();
  testOneByteAndSplitHeaderDelimiter();
  testMultiMessageSingleChunkAndPartialTrailing();
  testUtf8MultiByteSplitAcrossChunks();
  testInvalidHeadersAndJsonRecovery();
  await testRequestLatencyTimelineLogging();
  await testLunaBinaryResolutionAndMissingError();
  testCliDetectionAndServerArguments();
  testConvertersAndCapabilities();
  await testProviderRegistrationAndDispatch();
}

if (require.main === module) {
  runAll()
    .then(() => console.log("[neo_lsp_test] all checks passed"))
    .catch((err) => {
      console.error(err);
      process.exit(1);
    });
} else {
  module.exports = runAll;
}

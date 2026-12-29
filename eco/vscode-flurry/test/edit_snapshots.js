"use strict";

const assert = require("assert");
const { EventEmitter } = require("events");
const Module = require("module");
const path = require("path");
const { pathToFileURL } = require("url");
const rpc = require("../src/lsp_client");

// Capture the real providers and events. Only the host, transport and CLI
// are fake, so responses can settle in a deterministic order without sleeps.
function loadExtension(vscode, LspClient, spawn) {
  const file = require.resolve("../src/extension");
  const cached = require.cache[file];
  const load = Module._load;
  delete require.cache[file];
  Module._load = function (name, parent, main) {
    if (parent?.filename === file) {
      if (name === "vscode") return vscode;
      if (name === "./lsp_client") return { ...rpc, LspClient };
      if (name === "child_process") return { spawn, execFile: (_, args, opts, done) => done(null, "Usage: luna serve lsp") };
    }
    return load.call(this, name, parent, main);
  };
  try {
    return require(file);
  } finally {
    Module._load = load;
    if (cached) require.cache[file] = cached;
    else delete require.cache[file];
  }
}

module.exports = async function testEditSnapshots() {
  const callbacks = {};
  const commands = {};
  const watchers = [];
  const docs = [];
  const settings = { "anar.path": process.execPath };
  const disposable = () => ({ dispose() {} });
  const listen = (key) => (handler) => {
    callbacks[key] = handler;
    return disposable();
  };
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    window: {
      createOutputChannel: () => ({ appendLine() {} }),
      createStatusBarItem: () => ({ show() {} }),
      showInformationMessage() {},
    },
    commands: { registerCommand: (key, fn) => { commands[key] = fn; return disposable(); } },
    languages: new Proxy({
      createDiagnosticCollection: () => ({ delete() {}, clear() {} }),
      registerTypeDefinitionProvider: (_, provider) => { callbacks.types = provider; return disposable(); },
      registerImplementationProvider: (_, provider) => { callbacks.impl = provider; return disposable(); },
      registerInlayHintsProvider: (_, provider) => { callbacks.hints = provider; return disposable(); },
      registerSelectionRangeProvider: (_, provider) => { callbacks.selection = provider; return disposable(); },
      registerCodeActionsProvider: (_, provider) => { callbacks.actions = provider; return disposable(); },
      registerRenameProvider: (_, provider) => { callbacks.rename = provider; return disposable(); },
      registerDocumentFormattingEditProvider: (_, provider) => { callbacks.format = provider; return disposable(); },
    }, { get: (target, name) => target[name] || disposable }),
    SemanticTokensLegend: class {},
    Location: class { constructor(uri, range) { Object.assign(this, { uri, range }); } },
    SelectionRange: class { constructor(range, parent) { Object.assign(this, { range, parent }); } },
    InlayHint: class { constructor(position, label, kind) { Object.assign(this, { position, label, kind }); } },
    CodeActionKind: { QuickFix: { value: "quickfix" } },
    CodeAction: class { constructor(title, kind) { Object.assign(this, { title, kind }); } },
    workspace: {
      textDocuments: docs,
      onDidOpenTextDocument: listen("open"),
      onDidCloseTextDocument: listen("close"),
      onDidChangeTextDocument: listen("change"),
      onDidSaveTextDocument: listen("save"),
      onDidChangeWorkspaceFolders: listen("folders"),
      onDidChangeConfiguration: listen("config"),
      createFileSystemWatcher() {
        const events = {};
        watchers.push(events);
        return {
          onDidCreate(fn) { events.create = fn; },
          onDidChange(fn) { events.change = fn; },
          onDidDelete(fn) { events.delete = fn; },
          dispose() {},
        };
      },
      getConfiguration: () => ({ get: (key, fallback) => settings[key] ?? fallback }),
    },
    Position: class { constructor(line, character) { Object.assign(this, { line, character }); } },
    Range: class { constructor(start, end) { Object.assign(this, { start, end }); } },
    Uri: { parse: (uri) => uri },
    TextEdit: { replace: (range, newText) => ({ range, newText }) },
    WorkspaceEdit: class {
      constructor() { this.changes = []; }
      replace(uri, range, text) { this.changes.push([uri, range, text]); }
    },
  };

  let client;
  const pending = [];
  const sent = [];
  class Client extends rpc.LspClient {
    async initialize({ capabilities }) {
      assert.ok(capabilities.workspace.workspaceEdit.documentChanges);
      client = this;
      this.running = true;
      return { capabilities: { typeDefinitionProvider: true, implementationProvider: true,
        inlayHintProvider: true, selectionRangeProvider: true, codeActionProvider: true } };
    }
    isRunning() { return this.running; }
    async stop() { this.running = false; this.emit("exit", { intentional: true }); }
    sendNotification(method) { sent.push(method); }
    sendRequest(method, params) {
      return new Promise((resolve, reject) => pending.push({ method, params, resolve, reject }));
    }
  }

  const children = [];
  function spawn(_binary, args) {
    assert.strictEqual(args[0], "fmt");
    const child = new EventEmitter();
    child.stdout = new EventEmitter();
    child.stdin = new EventEmitter();
    child.stdin.end = (source) => { child.source = source; };
    children.push(child);
    return child;
  }

  function open(name, version = 1) {
    const file = path.join(__dirname, name);
    const doc = {
      uri: { scheme: "file", fsPath: file, toString: () => pathToFileURL(file).href },
      languageId: "flurry", version, lineCount: 1, isClosed: false,
      getText: () => "fn  read() {}",
      lineAt() { assert.ok(!this.isClosed); return { text: this.getText() }; },
    };
    docs.push(doc);
    callbacks.open(doc);
    return doc;
  }
  function reopen(doc) {
    doc.isClosed = true;
    docs.splice(docs.indexOf(doc), 1);
    callbacks.close(doc);
    return open(path.basename(doc.uri.fsPath), doc.version);
  }
  function change(doc) {
    doc.version++;
    callbacks.change({ document: doc, contentChanges: [{ range, text: "name", rangeLength: 4 }] });
  }
  function request(name) {
    const item = pending.shift();
    assert.strictEqual(item?.method, "textDocument/" + name);
    return item;
  }
  function finishCli() {
    const child = children.shift();
    assert.strictEqual(child.source, "fn  read() {}");
    child.stdout.emit("data", Buffer.from("fn read() {}\n"));
    child.emit("close", 0);
  }

  const position = { line: 0, character: 4 };
  const range = { start: position, end: { line: 0, character: 8 } };
  const textEdits = [{ range, newText: "load" }];
  const extension = loadExtension(vscode, Client, spawn);
  try {
    await extension.activate({ extensionPath: __dirname, subscriptions: [] });
    assert.deepStrictEqual(client.args.slice(0, 3), ["serve", "lsp", "--stdio"]);
    let owner = open("api.fl");
    let peer = open("caller.fl");
    const uri = owner.uri.toString();
    const types = callbacks.types.provideTypeDefinition(owner, position);
    request("typeDefinition").resolve({ uri, range });
    assert.strictEqual((await types)[0].uri, uri);
    const impl = callbacks.impl.provideImplementation(owner, position);
    request("implementation").resolve([{ uri, range }]);
    assert.strictEqual((await impl)[0].range.end.character, 8);
    const selected = callbacks.selection.provideSelectionRanges(owner, [position]);
    request("selectionRange").resolve([{ range, parent: { range } }]);
    assert.strictEqual((await selected)[0].parent.range.start.character, 4);
    const hints = callbacks.hints.provideInlayHints(owner, range);
    request("inlayHint").resolve([{ position, label: ": u32", kind: 1 }]);
    assert.strictEqual((await hints)[0].label, ": u32");
    const fix = (version) => ({ title: "Replace", kind: "quickfix", edit: {
      documentChanges: [{ textDocument: { uri, version }, edits: textEdits }],
    } });
    const actions = () => callbacks.actions.provideCodeActions(owner, range, {});
    const first = actions();
    const req = request("codeAction");
    assert.strictEqual(req.params.textDocument.version, owner.version);
    req.resolve([fix(owner.version), fix(owner.version + 1)]);
    assert.deepStrictEqual((await first).map((a) => a.edit.changes[0][2]), ["load"]);
    const staleFix = actions();
    change(peer);
    request("codeAction").resolve([fix(owner.version)]);
    assert.deepStrictEqual(await staleFix, []);
    const plan = { changes: { [owner.uri]: textEdits, [peer.uri]: textEdits } };
    const rename = (token) => callbacks.rename.provideRenameEdits(owner, position, "load", token);
    const prepare = () => callbacks.rename.prepareRename(owner, position);
    const format = (token) => callbacks.format.provideDocumentFormattingEdits(owner, {}, token);

    async function stale(edit) {
      const reply = rename();
      edit();
      request("rename").resolve(plan);
      await assert.rejects(reply, /retry/i);
    }

    let reply = prepare();
    request("prepareRename").resolve({ range, placeholder: "read" });
    assert.strictEqual((await reply).placeholder, "read");
    reply = prepare();
    change(peer);
    request("prepareRename").resolve({ range, placeholder: "read" });
    await assert.rejects(reply, /retry/i);

    await stale(() => change(peer));
    await stale(() => { peer = reopen(peer); });
    await stale(() => callbacks.save(peer));
    await stale(() => callbacks.folders({ added: [], removed: [] }));
    await stale(() => { owner.version++; });
    await stale(() => watchers[0].change(peer.uri));
    const watched = "workspace/didChangeWatchedFiles";
    await stale(() => watchers[0].create({ fsPath: "sibling.fl", toString: () => "file:///sibling.fl" }));
    assert.ok(!sent.includes(watched), "invalidate before flushing queued events");
    client.handleServerRequest("client/registerCapability", { registrations: [{
      method: watched, id: "include", registerOptions: { watchers: [{ globPattern: "**/asset.txt" }] },
    }] });
    await stale(() => watchers[1].change("file:///asset.txt"));
    assert.strictEqual(sent.filter((name) => name === watched).length, 1);

    const token = { isCancellationRequested: false };
    reply = rename(token);
    change(peer);
    token.isCancellationRequested = true;
    request("rename").resolve(plan);
    assert.strictEqual(await reply, null);
    reply = rename();
    change(peer);
    request("rename").reject(Object.assign(new Error(), { code: rpc.ERR_CANCELLED }));
    assert.strictEqual(await reply, null);

    reply = rename();
    await commands["flurry.restartServer"]();
    request("rename").resolve(plan);
    await assert.rejects(reply, /retry/i);
    reply = rename();
    callbacks.change({ document: peer, contentChanges: [] });
    request("rename").resolve(plan);
    assert.deepStrictEqual((await reply).changes.map(([uri]) => uri), Object.keys(plan.changes));

    // Formatting only depends on this document. Updating a peer is safe.
    reply = format();
    change(peer);
    request("formatting").resolve(textEdits);
    assert.strictEqual((await reply)[0].newText, "load");
    reply = format();
    change(owner);
    request("formatting").resolve(textEdits);
    assert.deepStrictEqual(await reply, []);
    const lateCancel = { isCancellationRequested: false };
    reply = format(lateCancel);
    lateCancel.isCancellationRequested = true;
    request("formatting").resolve(textEdits);
    assert.deepStrictEqual(await reply, []);
    reply = format();
    owner = reopen(owner);
    request("formatting").reject(new Error("unavailable"));
    assert.deepStrictEqual(await reply, []);
    assert.strictEqual(children.length, 0, "no fallback after reopening");

    reply = format();
    request("formatting").reject(new Error("unavailable"));
    await Promise.resolve();
    change(owner);
    finishCli();
    assert.deepStrictEqual(await reply, []);

    reply = format();
    request("formatting").reject(new Error("unavailable"));
    await Promise.resolve();
    finishCli();
    assert.strictEqual((await reply)[0].newText, "fn read() {}\n");

    settings["anar.enable"] = false;
    await callbacks.config({ affectsConfiguration: (key) => ["flurry", "flurry.anar.enable"].includes(key) });
    reply = format();
    owner = reopen(owner);
    finishCli();
    assert.deepStrictEqual(await reply, []);
    reply = format();
    finishCli();
    assert.strictEqual((await reply)[0].newText, "fn read() {}\n");
    assert.strictEqual(pending.length + children.length, 0);
  } finally {
    await extension.deactivate();
  }
};

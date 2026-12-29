"use strict";

const { spawn, execFile } = require("child_process");
const fs = require("fs");
const path = require("path");
const vscode = require("vscode");
const { LspClient, ERR_CANCELLED, ERR_TIMED_OUT } = require("./lsp_client");

const { watchedFiles, currentDiagnostics, watcherRegistrations } = require("./editor_events");

const LANGUAGE_ID = "flurry";
const DOCUMENT_SELECTOR = [{ scheme: "file", language: LANGUAGE_ID }];

const DEFAULT_TOKEN_TYPES = [
  "namespace",
  "type",
  "struct",
  "enum",
  "interface",
  "typeParameter",
  "parameter",
  "variable",
  "property",
  "enumMember",
  "function",
  "method",
  "macro",
  "keyword",
  "modifier",
  "comment",
  "string",
  "number",
  "operator",
];

const DEFAULT_TOKEN_MODIFIERS = [
  "declaration",
  "definition",
  "readonly",
  "modification",
  "documentation",
];

const MAX_AUTO_RESTARTS = 3;
const AUTO_RESTART_WINDOW_MS = 60_000;

/** @type {LspClient | null} */
let activeClient = null;
const externalChanges = watchedFiles(() => activeClient);
// A rename may touch other open packages or files known only to the
// server. Invalidate plans as soon as an input arrives, before debounce.
let workspaceRevision = 0;
/** @type {vscode.Disposable[]} */
let serverFeatureDisposables = [];
/** @type {vscode.OutputChannel | null} */
let outputChannel = null;
/** @type {vscode.DiagnosticCollection | null} */
let diagnosticCollection = null;
/** @type {vscode.StatusBarItem | null} */
let statusBarItem = null;
/** @type {Map<string, any[]>} */
let lastRawDiagnostics = new Map();
/** @type {number[]} */
let crashTimestamps = [];
/** @type {string} */
let activeServerLabel = "luna";
let launchGeneration = 0;
/** @type {string} */
let activeServerBinary = "";
/** @type {string | null} */
let activeServerSysroot = null;
/** @type {boolean} */
let legacyAnarWarned = false;

function syncWorkspace(method, params) {
  workspaceRevision++;
  externalChanges.flush();
  activeClient.sendNotification(method, params);
}

function queueWatchedInput(uri, type) {
  workspaceRevision++;
  externalChanges.push(uri.toString(), type);
}

function currentDocument(doc, version) {
  return !doc.isClosed && doc.version === version && vscode.workspace.textDocuments.includes(doc);
}

/**
 * @param {vscode.ExtensionContext} context
 */
async function activate(context) {
  outputChannel = vscode.window.createOutputChannel("Flurry Language Server (luna lsp)");
  diagnosticCollection = vscode.languages.createDiagnosticCollection(LANGUAGE_ID);
  statusBarItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 10);
  statusBarItem.command = "flurry.showOutputChannel";
  statusBarItem.text = "$(sync~spin) Flurry: starting";
  statusBarItem.tooltip = "Flurry Language Server (luna lsp)";
  statusBarItem.show();

  context.subscriptions.push(outputChannel, diagnosticCollection, statusBarItem);

  context.subscriptions.push(
    vscode.commands.registerCommand("flurry.showOutputChannel", () => {
      if (outputChannel) {
        outputChannel.show(true);
      }
    }),
    vscode.commands.registerCommand("flurry.restartServer", async () => {
      crashTimestamps = [];
      await restartLanguageServer(context, true);
    }),
    // Register the document formatter once at activation so formatting never hangs
    // on LSP restarts and works even if `flurry.anar.enable` is false (via `luna fmt`).
    vscode.languages.registerDocumentFormattingEditProvider(DOCUMENT_SELECTOR, {
      async provideDocumentFormattingEdits(doc, options, token) {
        return provideFlurryFormattingEdits(context.extensionPath, doc, options, token);
      },
    })
  );

  // Sync open/change/save/close events for `.fl` documents.
  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (isFlurryDocument(doc) && activeClient && activeClient.isRunning()) {
        syncWorkspace("textDocument/didOpen", {
          textDocument: {
            uri: doc.uri.toString(),
            languageId: LANGUAGE_ID,
            version: doc.version,
            text: doc.getText(),
          },
        });
      }
    }),
    vscode.workspace.onDidChangeTextDocument((event) => {
      if (!isFlurryDocument(event.document) || !activeClient || !activeClient.isRunning()) {
        return;
      }
      if (event.contentChanges.length === 0) {
        return;
      }
      const contentChanges = event.contentChanges.map((change) => ({
        range: toLspRange(change.range),
        rangeLength: change.rangeLength,
        text: change.text,
      }));
      syncWorkspace("textDocument/didChange", {
        textDocument: {
          uri: event.document.uri.toString(),
          version: event.document.version,
        },
        contentChanges,
      });
    }),
    vscode.workspace.onDidSaveTextDocument((doc) => {
      if (isFlurryDocument(doc) && activeClient && activeClient.isRunning()) {
        syncWorkspace("textDocument/didSave", {
          textDocument: { uri: doc.uri.toString() },
        });
      }
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      if (!isFlurryDocument(doc)) {
        return;
      }
      lastRawDiagnostics.delete(doc.uri.toString());
      if (diagnosticCollection) {
        diagnosticCollection.delete(doc.uri);
      }
      if (activeClient && activeClient.isRunning()) {
        syncWorkspace("textDocument/didClose", {
          textDocument: { uri: doc.uri.toString() },
        });
      }
    }),
    vscode.workspace.onDidChangeWorkspaceFolders((event) => {
      if (!activeClient || !activeClient.isRunning()) {
        return;
      }
      syncWorkspace("workspace/didChangeWorkspaceFolders", {
        event: {
          added: event.added.map((f) => ({ uri: f.uri.toString(), name: f.name })),
          removed: event.removed.map((f) => ({ uri: f.uri.toString(), name: f.name })),
        },
      });
    }),
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      if (!event.affectsConfiguration("flurry")) {
        return;
      }
      if (
        event.affectsConfiguration("flurry.anar.enable") ||
        event.affectsConfiguration("flurry.anar.path") ||
        event.affectsConfiguration("flurry.anar.extraArgs")
      ) {
        crashTimestamps = [];
        await restartLanguageServer(context, false);
        return;
      }
      if (event.affectsConfiguration("flurry.diagnostics.ignoreNameResolutionErrors")) {
        reapplyDiagnosticFilters();
        refreshRunningStatusBar();
      }
      if (activeClient && activeClient.isRunning()) {
        syncWorkspace("workspace/didChangeConfiguration", {
          settings: { flurry: readFlurrySettings(activeServerSysroot) },
        });
      }
    })
  );

  // Watch external `.fl` and manifest changes on disk (skipping redundant `change` events for open `.fl` buffers).
  const watcher = vscode.workspace.createFileSystemWatcher(
    "**/{*.fl,flurry.toml,luna.lock}"
  );
  const notifyWatched = (uri, type) => {
    if (!activeClient || !activeClient.isRunning()) {
      return;
    }
    const base = path.basename(uri.fsPath || "");
    if (base === "flurryfmt.fl") {
      return;
    }
    if (type === 2 && base.endsWith(".fl") && base !== "package.fl") {
      const uriStr = uri.toString();
      const isOpen = (vscode.workspace.textDocuments || []).some(
        (doc) => doc.uri.toString() === uriStr
      );
      if (isOpen) {
        // The editor owns the overlay, but its reload event may still be pending.
        workspaceRevision++;
        return;
      }
    }
    queueWatchedInput(uri, type);
  };
  watcher.onDidCreate((uri) => notifyWatched(uri, 1));
  watcher.onDidChange((uri) => notifyWatched(uri, 2));
  watcher.onDidDelete((uri) => notifyWatched(uri, 3));
  context.subscriptions.push(watcher, externalChanges);

  await startLanguageServer(context, false);
}

async function deactivate() {
  launchGeneration++;
  externalChanges.dispose();
  disposeFeatureProviders();
  lastRawDiagnostics.clear();
  if (activeClient) {
    const client = activeClient;
    activeClient = null;
    await client.stop();
  }
}

/**
 * @param {vscode.ExtensionContext} context
 * @param {boolean} notifyUser
 */
async function restartLanguageServer(context, notifyUser) {
  externalChanges.dispose();
  disposeFeatureProviders();
  lastRawDiagnostics.clear();
  if (diagnosticCollection) {
    diagnosticCollection.clear();
  }
  if (activeClient) {
    const prev = activeClient;
    activeClient = null;
    await prev.stop();
  }
  await startLanguageServer(context, notifyUser);
}

/**
 * @param {vscode.ExtensionContext} context
 * @param {boolean} notifyUser
 */
async function startLanguageServer(context, notifyUser) {
  const generation = ++launchGeneration;
  const cfg = vscode.workspace.getConfiguration("flurry");
  if (!cfg.get("anar.enable", true)) {
    updateStatusBar("$(circle-slash) Flurry: LSP disabled", "luna lsp language server is disabled");
    return;
  }

  const configuredPath = cfg.get("anar.path", "");
  const sysrootPath = resolveSysroot(context.extensionPath, cfg.get("anar.sysroot", ""));
  const legacyConfigured = isLegacyAnarBinary(configuredPath);
  const binaryPath = resolveLunaBinary(context.extensionPath, configuredPath, sysrootPath);
  if (!binaryPath) {
    const msg = legacyConfigured
      ? `Setting \`flurry.anar.path\` points to a retired standalone \`anar\` binary (${configuredPath}), and no \`luna\` executable was found. Build \`luna\` (\`cargo build --release -p luna\`) and clear or update \`flurry.anar.path\` in Settings.`
      : "Could not find the `luna` executable. Build luna with `cargo build --release -p luna` (or `python3 -B development/cargo.py build --release -p luna`) or set `flurry.anar.path` in Settings.";
    logLine(`[warn] ${msg}`);
    updateStatusBar("$(warning) Flurry: luna not found", msg);
    if (notifyUser || legacyConfigured) {
      vscode.window.showWarningMessage(msg, "Open Settings").then((choice) => {
        if (choice === "Open Settings") {
          vscode.commands.executeCommand("workbench.action.openSettings", "flurry.anar.path");
        }
      });
    }
    return;
  }

  if (legacyConfigured) {
    const warnMsg = `Ignoring legacy standalone \`anar\` binary in flurry.anar.path (${configuredPath}); using \`luna\` at ${binaryPath}. Clear or update \`flurry.anar.path\` in Settings.`;
    logLine(`[warn] ${warnMsg}`);
    if (!legacyAnarWarned) {
      legacyAnarWarned = true;
      vscode.window.showWarningMessage(warnMsg, "Open Settings").then((choice) => {
        if (choice === "Open Settings") {
          vscode.commands.executeCommand("workbench.action.openSettings", "flurry.anar.path");
        }
      });
    }
  }

  const extraArgs = cfg.get("anar.extraArgs", []);
  const ignoreResolve = cfg.get("diagnostics.ignoreNameResolutionErrors", false);

  const workspaceFolders = vscode.workspace.workspaceFolders || [];
  const cwd =
    workspaceFolders.length > 0 ? workspaceFolders[0].uri.fsPath : context.extensionPath;

  const args = await launchArguments(binaryPath, cwd, sysrootPath, extraArgs, ignoreResolve);
  if (generation !== launchGeneration) return;
  logLine(`[info] Starting luna lsp: ${binaryPath} ${args.join(" ")}`);
  updateStatusBar("$(sync~spin) Flurry: starting", `Starting ${binaryPath}`);

  const subscriptions = watcherRegistrations(vscode, (uri, type) => {
    if (activeClient === client && client.isRunning()) queueWatchedInput(uri, type);
  });
  const client = new LspClient({
    handleServerRequest: subscriptions.request,
    command: binaryPath,
    args,
    cwd,
    logger: logLine,
    getTraceLevel: () =>
      vscode.workspace.getConfiguration("flurry").get("trace.server", "off"),
  });

  client.on("notification:textDocument/publishDiagnostics", (params) => {
    if (activeClient === client) handlePublishDiagnostics(params);
  });

  client.on("notification:window/showMessage", (params) => {
    if (activeClient !== client || typeof params?.message !== "string" || !params.message.trim()) {
      return;
    }
    switch (params.type) {
      case 1: vscode.window.showErrorMessage(params.message); break;
      case 2: vscode.window.showWarningMessage(params.message); break;
      case 3: vscode.window.showInformationMessage(params.message); break;
      case 4: logLine(`[lsp] ${params.message}`); break;
    }
  });

  let serverInitialized = false;

  client.on("exit", ({ code, signal, intentional }) => {
    subscriptions.dispose();
    if (!intentional && activeClient === client) {
      const detail = `luna lsp exited unexpectedly (code=${code}, signal=${signal || "none"})`;
      logLine(`[error] ${detail}`);
      activeClient = null;
      disposeFeatureProviders();

      if (!serverInitialized) {
        updateStatusBar(
          "$(error) Flurry: init failed",
          `${detail}\nClick to view logs or check flurry.anar.path.`
        );
        return;
      }

      const now = Date.now();
      crashTimestamps = crashTimestamps.filter((ts) => now - ts < AUTO_RESTART_WINDOW_MS);
      if (crashTimestamps.length < MAX_AUTO_RESTARTS) {
        crashTimestamps.push(now);
        const attempt = crashTimestamps.length;
        const delayMs = attempt * 500;
        logLine(`[info] Scheduling automatic luna lsp restart (${attempt}/${MAX_AUTO_RESTARTS}) in ${delayMs}ms`);
        updateStatusBar("$(sync~spin) Flurry: restarting", detail);
        setTimeout(() => {
          if (!activeClient) {
            startLanguageServer(context, false);
          }
        }, delayMs);
      } else {
        updateStatusBar("$(error) Flurry: stopped", `${detail}\nClick to view logs or run Restart Language Server.`);
      }
    }
  });

  activeClient = client;

  try {
    const rootUri = workspaceFolders.length > 0 ? workspaceFolders[0].uri.toString() : null;
    const initResult = await client.initialize({
      processId: process.pid,
      rootUri,
      workspaceFolders: workspaceFolders.map((f) => ({
        uri: f.uri.toString(),
        name: f.name,
      })),
      initializationOptions: {
        flurry: readFlurrySettings(sysrootPath),
      },
      capabilities: buildClientCapabilities(),
    });

    if (activeClient !== client) {
      await client.stop();
      return;
    }

    serverInitialized = true;

    registerFeatureProviders(initResult);

    // Push all currently open `.fl` buffers immediately after initialization.
    for (const doc of vscode.workspace.textDocuments) {
      if (isFlurryDocument(doc)) {
        syncWorkspace("textDocument/didOpen", {
          textDocument: {
            uri: doc.uri.toString(),
            languageId: LANGUAGE_ID,
            version: doc.version,
            text: doc.getText(),
          },
        });
      }
    }

    const serverName =
      (initResult && initResult.serverInfo && initResult.serverInfo.name) || "luna";
    const version =
      initResult && initResult.serverInfo && initResult.serverInfo.version
        ? ` v${initResult.serverInfo.version}`
        : "";
    activeServerLabel = `${serverName}${version}`;
    activeServerBinary = binaryPath;
    activeServerSysroot = sysrootPath;
    refreshRunningStatusBar();

    if (notifyUser) {
      vscode.window.showInformationMessage(`Flurry language server restarted (${activeServerLabel}).`);
    }
  } catch (err) {
    logLine(`[error] Failed to initialize luna lsp: ${err.message}`);
    updateStatusBar("$(error) Flurry: init failed", err.message);
    if (activeClient === client) {
      activeClient = null;
    }
    await client.stop();
  }
}

function refreshRunningStatusBar() {
  if (!activeClient || !activeClient.isRunning()) {
    return;
  }
  const ignoreResolve = vscode.workspace
    .getConfiguration("flurry")
    .get("diagnostics.ignoreNameResolutionErrors", false);
  const suffix = ignoreResolve ? " (E4xxx ignored)" : "";
  const tooltipLines = [
    `${activeServerLabel} (${activeServerBinary})`,
    activeServerSysroot ? `sysroot: ${activeServerSysroot}` : null,
    ignoreResolve ? "Name-resolution diagnostics (E4xxx): ignored" : null,
  ].filter(Boolean);
  updateStatusBar(`$(check) Flurry: ${activeServerLabel}${suffix}`, tooltipLines.join("\n"));
}

/**
 * Format a Flurry document via live `luna lsp` (fast-path, non-blocking) with timeout & cancellation
 * safety, falling back to `luna fmt --emit stdout` when the language server is disabled/unavailable.
 *
 * @param {string} extensionPath
 * @param {vscode.TextDocument} doc
 * @param {vscode.FormattingOptions} options
 * @param {vscode.CancellationToken} token
 * @returns {Promise<vscode.TextEdit[]>}
 */
async function provideFlurryFormattingEdits(extensionPath, doc, options, token) {
  const cfg = vscode.workspace.getConfiguration("flurry");
  if (!cfg.get("format.enable", true)) {
    return [];
  }
  const version = doc.version;
  const client = activeClient;
  const current = () => !token?.isCancellationRequested && activeClient === client && currentDocument(doc, version);
  if (!current()) {
    return [];
  }
  const rawTimeout = cfg.get("format.timeoutMs", 5000);
  const timeoutMs =
    typeof rawTimeout === "number" && Number.isFinite(rawTimeout)
      ? Math.max(500, Math.min(30000, rawTimeout))
      : 5000;

  if (client && client.isRunning()) {
    try {
      externalChanges.flush();
      const res = await client.sendRequest(
        "textDocument/formatting",
        {
          textDocument: { uri: doc.uri.toString() },
          options: {
            tabSize: options ? options.tabSize : 4,
            insertSpaces: options ? options.insertSpaces : true,
          },
        },
        token,
        timeoutMs
      );
      if (!current() || !Array.isArray(res)) {
        return [];
      }
      return res.map((edit) => vscode.TextEdit.replace(fromLspRange(edit.range), edit.newText));
    } catch (err) {
      if (!current()) return [];
      if (isIgnorableRequestError(err)) {
        logLine(`[format] skipped: ${err.message}`);
        return [];
      }
      logLine(`[format] LSP formatting error, falling back to luna fmt: ${err.message}`);
    }
  }

  // Fallback: direct `luna fmt --emit stdout --stdin-filepath <file>` (e.g. when LSP is disabled).
  const sysrootPath = resolveSysroot(extensionPath, cfg.get("anar.sysroot", ""));
  const binaryPath = resolveLunaBinary(extensionPath, cfg.get("anar.path", ""), sysrootPath);
  if (!binaryPath) {
    return [];
  }
  return formatViaCli(binaryPath, doc, token, timeoutMs, current);
}

/**
 * Invoke `luna fmt --emit stdout --stdin-filepath <path> -` asynchronously with cancellation & timeout.
 * @param {string} binaryPath
 * @param {vscode.TextDocument} doc
 * @param {vscode.CancellationToken} token
 * @param {number} timeoutMs
 * @param {() => boolean} current
 * @returns {Promise<vscode.TextEdit[]>}
 */
function formatViaCli(binaryPath, doc, token, timeoutMs, current) {
  return new Promise((resolve) => {
    if (!current()) {
      resolve([]);
      return;
    }
    const sourceText = doc.getText();
    const filePath = doc.uri.fsPath;
    const cwd = path.dirname(filePath);
    const child = spawn(
      binaryPath,
      ["fmt", "--emit", "stdout", "--stdin-filepath", filePath, "-"],
      { cwd, stdio: ["pipe", "pipe", "pipe"] }
    );

    const outChunks = [];
    let settled = false;
    let cancelDisposable = null;
    let timer = null;

    const finish = (edits) => {
      if (settled) {
        return;
      }
      settled = true;
      if (cancelDisposable) {
        try {
          cancelDisposable.dispose();
        } catch (_) {
          // ignore
        }
      }
      if (timer !== null) {
        clearTimeout(timer);
      }
      resolve(edits);
    };

    if (token && typeof token.onCancellationRequested === "function") {
      cancelDisposable = token.onCancellationRequested(() => {
        try {
          child.kill("SIGKILL");
        } catch (_) {
          // ignore
        }
        finish([]);
      });
    }

    timer = setTimeout(() => {
      logLine(`[format] luna fmt timed out after ${timeoutMs}ms for ${filePath}`);
      try {
        child.kill("SIGKILL");
      } catch (_) {
        // ignore
      }
      finish([]);
    }, timeoutMs);
    if (typeof timer.unref === "function") {
      timer.unref();
    }

    child.stdout.on("data", (chunk) => outChunks.push(chunk));
    child.on("error", (err) => {
      logLine(`[format] failed to launch luna fmt: ${err.message}`);
      finish([]);
    });
    child.on("close", (code) => {
      if (settled || code !== 0 || !current()) {
        // Never compute a replacement range from a newer or closed document.
        finish([]);
        return;
      }
      const formatted = Buffer.concat(outChunks).toString("utf8");
      if (formatted === sourceText) {
        finish([]);
        return;
      }
      const lastLine = Math.max(0, doc.lineCount - 1);
      const lastChar = doc.lineAt(lastLine).text.length;
      const fullRange = new vscode.Range(
        new vscode.Position(0, 0),
        new vscode.Position(lastLine, lastChar)
      );
      finish([vscode.TextEdit.replace(fullRange, formatted)]);
    });

    if (child.stdin) {
      child.stdin.on("error", () => {});
      child.stdin.end(sourceText, "utf8");
    }
  });
}

// WorkspaceEdit.changes contains unversioned ranges. Validate the
// snapshot immediately before converting either rename response.
async function requestRename(doc, pos, token, newName) {
  if (token?.isCancellationRequested) return null;
  const client = activeClient;
  if (!client?.isRunning()) {
    throw new Error("luna lsp language server is not running");
  }
  externalChanges.flush();
  const version = doc.version;
  const revision = workspaceRevision;
  const preparing = newName === undefined;
  const method = preparing ? "textDocument/prepareRename" : "textDocument/rename";
  const params = toTextDocumentPosition(doc, pos);
  if (!preparing) params.newName = newName;

  let result;
  let failure;
  try {
    result = await client.sendRequest(method, params, token);
  } catch (err) {
    failure = err;
  }
  if (token?.isCancellationRequested || failure?.code === ERR_CANCELLED) return null;
  if (client !== activeClient || !client.isRunning() ||
      revision !== workspaceRevision || !currentDocument(doc, version)) {
    throw new Error("The Flurry workspace changed during rename. Please retry Rename (F2).");
  }
  if (failure) {
    if (preparing) throw failure;
    if (!isIgnorableRequestError(failure)) logLine(`[lsp] ${method} failed: ${failure.message}`);
    return null;
  }

  if (preparing) {
    if (!result) throw new Error("Cannot rename symbol at this position");
    if (!result.range) return fromLspRange(result);
    const range = fromLspRange(result.range);
    return { range, placeholder: result.placeholder || doc.getText(range) };
  }
  if (!result?.changes) return null;
  const edit = new vscode.WorkspaceEdit();
  for (const [uriStr, edits] of Object.entries(result.changes)) {
    const uri = vscode.Uri.parse(uriStr);
    if (Array.isArray(edits)) {
      for (const change of edits) {
        edit.replace(uri, fromLspRange(change.range), change.newText);
      }
    }
  }
  return edit;
}

async function safeLspRequest(method, params, token, fallback, timeoutMs) {
  if (!activeClient || !activeClient.isRunning()) {
    return fallback;
  }
  try {
    externalChanges.flush();
    return await activeClient.sendRequest(method, params, token, timeoutMs);
  } catch (err) {
    if (!isIgnorableRequestError(err)) {
      logLine(`[lsp] ${method} failed: ${err.message}`);
    }
    return fallback;
  }
}

function isIgnorableRequestError(err) {
  return Boolean(err && (err.code === ERR_CANCELLED || err.code === ERR_TIMED_OUT));
}

function registerFeatureProviders(initResult) {
  disposeFeatureProviders();

  const caps = (initResult && initResult.capabilities) || {};
  const legendSpec =
    caps.semanticTokensProvider && caps.semanticTokensProvider.legend
      ? caps.semanticTokensProvider.legend
      : { tokenTypes: DEFAULT_TOKEN_TYPES, tokenModifiers: DEFAULT_TOKEN_MODIFIERS };

  const legend = new vscode.SemanticTokensLegend(
    Array.isArray(legendSpec.tokenTypes) ? legendSpec.tokenTypes : DEFAULT_TOKEN_TYPES,
    Array.isArray(legendSpec.tokenModifiers) ? legendSpec.tokenModifiers : DEFAULT_TOKEN_MODIFIERS
  );

  if (caps.typeDefinitionProvider) {
    serverFeatureDisposables.push(vscode.languages.registerTypeDefinitionProvider(DOCUMENT_SELECTOR, {
      async provideTypeDefinition(doc, pos, token) {
        return fromLspLocations(await safeLspRequest(
          "textDocument/typeDefinition", toTextDocumentPosition(doc, pos), token, null
        ));
      },
    }));
  }
  if (caps.implementationProvider) {
    serverFeatureDisposables.push(vscode.languages.registerImplementationProvider(DOCUMENT_SELECTOR, {
      async provideImplementation(doc, pos, token) {
        return fromLspLocations(await safeLspRequest(
          "textDocument/implementation", toTextDocumentPosition(doc, pos), token, null
        ));
      },
    }));
  }
  if (caps.selectionRangeProvider) {
    serverFeatureDisposables.push(vscode.languages.registerSelectionRangeProvider(DOCUMENT_SELECTOR, {
      async provideSelectionRanges(doc, positions, token) {
        const result = await safeLspRequest("textDocument/selectionRange", {
          textDocument: { uri: doc.uri.toString() }, positions: positions.map(toLspPosition),
        }, token, null);
        if (!Array.isArray(result) || result.length !== positions.length) return undefined;
        return result.map((item) => {
          const ranges = [];
          for (let part = item; part; part = part.parent) ranges.push(fromLspRange(part.range));
          return ranges.reduceRight((parent, range) => new vscode.SelectionRange(range, parent), undefined);
        });
      },
    }));
  }
  if (caps.inlayHintProvider) {
    serverFeatureDisposables.push(vscode.languages.registerInlayHintsProvider(DOCUMENT_SELECTOR, {
      async provideInlayHints(doc, range, token) {
        const version = doc.version;
        const result = await safeLspRequest("textDocument/inlayHint", {
          textDocument: { uri: doc.uri.toString() }, range: toLspRange(range),
        }, token, []);
        if (!currentDocument(doc, version) || !Array.isArray(result)) return [];
        return result.filter((row) => typeof row.label === "string").map((row) => {
          const hint = new vscode.InlayHint(fromLspPosition(row.position), row.label, row.kind);
          hint.paddingLeft = Boolean(row.paddingLeft);
          hint.paddingRight = Boolean(row.paddingRight);
          return hint;
        });
      },
    }));
  }
  if (caps.codeActionProvider) {
    serverFeatureDisposables.push(vscode.languages.registerCodeActionsProvider(DOCUMENT_SELECTOR, {
      async provideCodeActions(doc, range, context, token) {
        const kind = vscode.CodeActionKind.QuickFix;
        if (context.only && !context.only.contains(kind)) return [];
        const version = doc.version;
        const uri = doc.uri.toString();
        const revision = workspaceRevision;
        const client = activeClient;
        const result = await safeLspRequest("textDocument/codeAction", {
          textDocument: { uri, version }, range: toLspRange(range),
          context: { only: [kind.value], diagnostics: [] },
        }, token, []);
        if (!currentDocument(doc, version) || client !== activeClient ||
            revision !== workspaceRevision || !Array.isArray(result)) return [];
        const actions = [];
        for (const row of result) {
          const changes = row.edit?.documentChanges;
          if (row.kind !== kind.value || changes?.length !== 1) continue;
          const change = changes[0];
          if (change.textDocument?.uri !== uri || change.textDocument.version !== version ||
              !Array.isArray(change.edits) || !change.edits.length) continue;
          const action = new vscode.CodeAction(row.title, kind);
          action.edit = new vscode.WorkspaceEdit();
          for (const edit of change.edits) {
            action.edit.replace(doc.uri, fromLspRange(edit.range), edit.newText);
          }
          actions.push(action);
        }
        return actions;
      },
    }, { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] }));
  }

  serverFeatureDisposables.push(
    vscode.languages.registerDefinitionProvider(DOCUMENT_SELECTOR, {
      async provideDefinition(doc, pos, token) {
        const res = await safeLspRequest(
          "textDocument/definition",
          toTextDocumentPosition(doc, pos),
          token,
          null
        );
        return fromLspLocations(res);
      },
    }),

    vscode.languages.registerDeclarationProvider(DOCUMENT_SELECTOR, {
      async provideDeclaration(doc, pos, token) {
        const res = await safeLspRequest(
          "textDocument/declaration",
          toTextDocumentPosition(doc, pos),
          token,
          null
        );
        return fromLspLocations(res);
      },
    }),

    vscode.languages.registerReferenceProvider(DOCUMENT_SELECTOR, {
      async provideReferences(doc, pos, context, token) {
        const res = await safeLspRequest(
          "textDocument/references",
          {
            ...toTextDocumentPosition(doc, pos),
            context: { includeDeclaration: Boolean(context && context.includeDeclaration) },
          },
          token,
          []
        );
        return fromLspLocations(res) || [];
      },
    }),

    vscode.languages.registerDocumentHighlightProvider(DOCUMENT_SELECTOR, {
      async provideDocumentHighlights(doc, pos, token) {
        const res = await safeLspRequest(
          "textDocument/documentHighlight",
          toTextDocumentPosition(doc, pos),
          token,
          []
        );
        if (!Array.isArray(res)) {
          return [];
        }
        return res.map((item) => {
          const kind =
            item.kind === 3
              ? vscode.DocumentHighlightKind.Write
              : item.kind === 2
                ? vscode.DocumentHighlightKind.Read
                : vscode.DocumentHighlightKind.Text;
          return new vscode.DocumentHighlight(fromLspRange(item.range), kind);
        });
      },
    }),

    vscode.languages.registerHoverProvider(DOCUMENT_SELECTOR, {
      async provideHover(doc, pos, token) {
        const res = await safeLspRequest(
          "textDocument/hover",
          toTextDocumentPosition(doc, pos),
          token,
          null
        );
        if (!res || !res.contents) {
          return null;
        }
        const md = new vscode.MarkdownString(
          typeof res.contents === "string" ? res.contents : res.contents.value || ""
        );
        md.isTrusted = false;
        return new vscode.Hover(md, res.range ? fromLspRange(res.range) : undefined);
      },
    }),

    vscode.languages.registerCompletionItemProvider(
      DOCUMENT_SELECTOR,
      {
        async provideCompletionItems(doc, pos, token) {
          const res = await safeLspRequest(
            "textDocument/completion",
            toTextDocumentPosition(doc, pos),
            token,
            []
          );
          const items = Array.isArray(res) ? res : res && Array.isArray(res.items) ? res.items : [];
          return items.map(fromLspCompletionItem);
        },
      },
      ".",
      "'",
      "%"
    ),

    vscode.languages.registerSignatureHelpProvider(
      DOCUMENT_SELECTOR,
      {
        async provideSignatureHelp(doc, pos, token) {
          const res = await safeLspRequest(
            "textDocument/signatureHelp",
            toTextDocumentPosition(doc, pos),
            token,
            null
          );
          if (!res || !Array.isArray(res.signatures) || res.signatures.length === 0) {
            return null;
          }
          const help = new vscode.SignatureHelp();
          help.activeSignature =
            typeof res.activeSignature === "number" ? res.activeSignature : 0;
          help.activeParameter =
            typeof res.activeParameter === "number" ? res.activeParameter : 0;
          help.signatures = res.signatures.map((sig) => {
            const info = new vscode.SignatureInformation(
              sig.label,
              sig.documentation
                ? new vscode.MarkdownString(sig.documentation.value || sig.documentation)
                : undefined
            );
            if (Array.isArray(sig.parameters)) {
              info.parameters = sig.parameters.map(
                (p) => new vscode.ParameterInformation(p.label, p.documentation)
              );
            }
            return info;
          });
          return help;
        },
      },
      "(",
      "<",
      ","
    ),

    vscode.languages.registerDocumentSymbolProvider(DOCUMENT_SELECTOR, {
      async provideDocumentSymbols(doc, token) {
        const res = await safeLspRequest(
          "textDocument/documentSymbol",
          { textDocument: { uri: doc.uri.toString() } },
          token,
          []
        );
        if (!Array.isArray(res)) {
          return [];
        }
        return res.map(fromLspDocumentSymbol);
      },
    }),

    vscode.languages.registerWorkspaceSymbolProvider({
      async provideWorkspaceSymbols(query, token) {
        const res = await safeLspRequest("workspace/symbol", { query: query || "" }, token, []);
        if (!Array.isArray(res)) {
          return [];
        }
        return res.map(
          (sym) =>
            new vscode.SymbolInformation(
              sym.name,
              fromLspSymbolKind(sym.kind),
              sym.containerName || "",
              new vscode.Location(
                vscode.Uri.parse(sym.location.uri),
                fromLspRange(sym.location.range)
              )
            )
        );
      },
    }),

    vscode.languages.registerRenameProvider(DOCUMENT_SELECTOR, {
      prepareRename(doc, pos, token) {
        return requestRename(doc, pos, token);
      },
      provideRenameEdits(doc, pos, newName, token) {
        return requestRename(doc, pos, token, newName);
      },
    }),

    vscode.languages.registerFoldingRangeProvider(DOCUMENT_SELECTOR, {
      async provideFoldingRanges(doc, _context, token) {
        const res = await safeLspRequest(
          "textDocument/foldingRange",
          { textDocument: { uri: doc.uri.toString() } },
          token,
          []
        );
        if (!Array.isArray(res)) {
          return [];
        }
        return res.map((r) => {
          const kind =
            r.kind === "comment"
              ? vscode.FoldingRangeKind.Comment
              : r.kind === "imports"
                ? vscode.FoldingRangeKind.Imports
                : vscode.FoldingRangeKind.Region;
          return new vscode.FoldingRange(r.startLine, r.endLine, kind);
        });
      },
    }),

    vscode.languages.registerDocumentSemanticTokensProvider(
      DOCUMENT_SELECTOR,
      {
        async provideDocumentSemanticTokens(doc, token) {
          const res = await safeLspRequest(
            "textDocument/semanticTokens/full",
            { textDocument: { uri: doc.uri.toString() } },
            token,
            null
          );
          if (!res || !Array.isArray(res.data)) {
            return null;
          }
          return new vscode.SemanticTokens(new Uint32Array(res.data));
        },
      },
      legend
    )
  );
}

function disposeFeatureProviders() {
  for (const d of serverFeatureDisposables) {
    try {
      d.dispose();
    } catch (_) {
      // Ignore disposal error
    }
  }
  serverFeatureDisposables = [];
}

/**
 * Returns true if an LSP diagnostic represents a name-resolution error (`E4000..=E4999`).
 * @param {{ code?: string | number }} diag
 * @returns {boolean}
 */
function isNameResolutionDiagnostic(diag) {
  if (!diag || diag.code === undefined || diag.code === null) {
    return false;
  }
  const codeStr = String(diag.code);
  const match = /^E(\d{4})$/.exec(codeStr);
  if (!match) {
    return false;
  }
  const num = Number.parseInt(match[1], 10);
  return num >= 4000 && num <= 4999;
}

/**
 * Filter raw LSP diagnostics according to `ignoreNameResolutionErrors`.
 * @param {any[]} rawList
 * @param {boolean} ignoreNameResolutionErrors
 * @returns {any[]}
 */
function filterLspDiagnostics(rawList, ignoreNameResolutionErrors) {
  if (!Array.isArray(rawList)) {
    return [];
  }
  if (!ignoreNameResolutionErrors) {
    return rawList;
  }
  return rawList.filter((d) => !isNameResolutionDiagnostic(d));
}

function applyDiagnosticsForUri(uriStr, rawList) {
  if (!diagnosticCollection) {
    return;
  }
  const ignoreResolve = vscode.workspace
    .getConfiguration("flurry")
    .get("diagnostics.ignoreNameResolutionErrors", false);
  const filtered = filterLspDiagnostics(rawList, ignoreResolve);
  const uri = vscode.Uri.parse(uriStr);
  const converted = filtered.map((d) => {
    const severity =
      d.severity === 1
        ? vscode.DiagnosticSeverity.Error
        : d.severity === 2
          ? vscode.DiagnosticSeverity.Warning
          : d.severity === 3
            ? vscode.DiagnosticSeverity.Information
            : vscode.DiagnosticSeverity.Hint;
    const diag = new vscode.Diagnostic(fromLspRange(d.range), d.message || "", severity);
    diag.source = d.source || "luna";
    if (d.code !== undefined) {
      diag.code = d.code;
    }
    return diag;
  });
  diagnosticCollection.set(uri, converted);
}

function reapplyDiagnosticFilters() {
  for (const [uriStr, rawList] of lastRawDiagnostics.entries()) {
    applyDiagnosticsForUri(uriStr, rawList);
  }
}

function handlePublishDiagnostics(params) {
  if (!diagnosticCollection || !params || typeof params.uri !== "string") {
    return;
  }
  if (!currentDiagnostics(params, vscode.workspace.textDocuments)) return;
  const rawList = Array.isArray(params.diagnostics) ? params.diagnostics : [];
  if (rawList.length > 0) {
    lastRawDiagnostics.set(params.uri, rawList);
  } else {
    lastRawDiagnostics.delete(params.uri);
  }
  applyDiagnosticsForUri(params.uri, rawList);
}

// Probe the selected executable, including renamed local bootstrap builds.
// Stage-0 and older Neo releases expose a top-level lsp command.
async function launchArguments(binary, cwd, sysroot, extra, ignoreResolve = false) {
  const nested = await new Promise((resolve) => {
    execFile(binary, ["serve", "lsp", "--help"], { cwd, timeout: 3000 }, (error, stdout) =>
      resolve(!error && /\bluna serve lsp\b/.test(stdout))
    );
  });
  return serverArguments(sysroot, extra, ignoreResolve, nested);
}

/** Build the single CLI's LSP subcommand without invoking a shell. */
function serverArguments(sysrootPath, extraArgs, ignoreNameResolutionErrors = false, nested = false) {
  const args = nested ? ["serve", "lsp", "--stdio"] : ["lsp", "--stdio"];
  if (sysrootPath) {
    args.push("--sysroot", sysrootPath);
  }
  if (ignoreNameResolutionErrors) {
    if (nested) args.push("-Z", "lsp-ignore-resolve-errors");
    else args.push("--ignore-resolve-errors");
  }
  if (Array.isArray(extraArgs)) {
    for (const arg of extraArgs) {
      if (typeof arg === "string" && arg.length > 0) {
        args.push(arg);
      }
    }
  }
  return args;
}

/**
 * Detect whether a configured path points to the retired standalone `anar` binary
 * (which does not accept `luna`'s `lsp` / `fmt` subcommands).
 * @param {string} filePath
 * @returns {boolean}
 */
function isLegacyAnarBinary(filePath) {
  if (!filePath || typeof filePath !== "string") {
    return false;
  }
  const trimmed = filePath.trim();
  if (trimmed.length === 0) {
    return false;
  }
  const base = path.basename(trimmed.replace(/\\/g, "/")).toLowerCase();
  return base === "anar" || base === "anar.exe";
}

/**
 * Discover the `luna` executable across explicit setting, workspace builds, sysroot parent, dev cache, and PATH.
 * Checks both `target/cargo/{release,debug}` (used by `development/cargo.py`) and standard `target/{release,debug}`,
 * picking the most recently built executable when multiple exist in the same root.
 * If `configuredPath` points to a retired standalone `anar` binary, ignores it and falls back to `luna` discovery.
 *
 * @param {string} extensionPath
 * @param {string} configuredPath
 * @param {string | null} [resolvedSysroot]
 * @returns {string | null}
 */
function resolveLunaBinary(extensionPath, configuredPath, resolvedSysroot = null) {
  const exeName = process.platform === "win32" ? "luna.exe" : "luna";
  if (configuredPath && configuredPath.trim().length > 0) {
    const expanded = configuredPath.trim();
    if (!isLegacyAnarBinary(expanded)) {
      if (isExecutableFile(expanded)) {
        return expanded;
      }
      return null;
    }
    // Legacy `.../anar`: prefer a sibling `luna` in the same directory if installed,
    // otherwise fall through to normal `luna` auto-discovery.
    const siblingLuna = path.join(path.dirname(expanded), exeName);
    if (isExecutableFile(siblingLuna)) {
      return siblingLuna;
    }
  }

  const seenRoots = new Set();
  const candidateRoots = [];
  const pushRoot = (root) => {
    if (root && !seenRoots.has(root)) {
      seenRoots.add(root);
      candidateRoots.push(root);
    }
  };

  for (const folder of vscode.workspace.workspaceFolders || []) {
    pushRoot(folder.uri.fsPath);
  }
  if (resolvedSysroot && typeof resolvedSysroot === "string" && resolvedSysroot.trim().length > 0) {
    pushRoot(path.dirname(resolvedSysroot.trim()));
  }
  // Walk up from the extension directory (e.g. `<repo>/eco/vscode-flurry`).
  let dir = extensionPath;
  for (let i = 0; i < 4; i++) {
    pushRoot(dir);
    const parent = path.dirname(dir);
    if (parent === dir) {
      break;
    }
    dir = parent;
  }

  const targetRelPaths = [
    path.join("target", "cargo", "release", exeName),
    path.join("target", "release", exeName),
    path.join("target", "cargo", "debug", exeName),
    path.join("target", "debug", exeName),
  ];

  for (const root of candidateRoots) {
    const found = [];
    for (const rel of targetRelPaths) {
      const full = path.join(root, rel);
      const mtime = executableMtimeMs(full);
      if (mtime !== null) {
        found.push({ full, mtime });
      }
    }
    if (found.length > 0) {
      found.sort((a, b) => b.mtime - a.mtime);
      return found[0].full;
    }
  }

  // Check shared Luna dev build cache if present on Linux/macOS.
  for (const sharedTarget of ["/tmp/luna-dev-002/target"]) {
    for (const profile of ["release", "debug"]) {
      const full = path.join(sharedTarget, profile, exeName);
      if (isExecutableFile(full)) {
        return full;
      }
    }
  }

  // Search system PATH.
  const pathEnv = process.env.PATH || "";
  for (const segment of pathEnv.split(path.delimiter)) {
    if (!segment) {
      continue;
    }
    const full = path.join(segment, exeName);
    if (isExecutableFile(full)) {
      return full;
    }
  }

  return null;
}

/**
 * Discover the Flurry `library/` sysroot directory.
 * @param {string} extensionPath
 * @param {string} configuredSysroot
 * @returns {string | null}
 */
function resolveSysroot(extensionPath, configuredSysroot) {
  if (configuredSysroot && configuredSysroot.trim().length > 0) {
    return configuredSysroot.trim();
  }

  const roots = [];
  for (const folder of vscode.workspace.workspaceFolders || []) {
    roots.push(folder.uri.fsPath);
  }
  let dir = extensionPath;
  for (let i = 0; i < 4; i++) {
    roots.push(dir);
    const parent = path.dirname(dir);
    if (parent === dir) {
      break;
    }
    dir = parent;
  }

  for (const root of roots) {
    const candidate = path.join(root, "library");
    if (isValidSysroot(candidate)) {
      return candidate;
    }
  }
  return null;
}

function isValidSysroot(dirPath) {
  try {
    return (
      fs.statSync(path.join(dirPath, "builtin")).isDirectory() &&
      fs.statSync(path.join(dirPath, "meta")).isDirectory()
    );
  } catch (_) {
    return false;
  }
}

function executableMtimeMs(filePath) {
  try {
    const st = fs.statSync(filePath);
    if (!st.isFile()) {
      return null;
    }
    if (process.platform !== "win32") {
      fs.accessSync(filePath, fs.constants.X_OK);
    }
    return st.mtimeMs;
  } catch (_) {
    return null;
  }
}

function isExecutableFile(filePath) {
  return executableMtimeMs(filePath) !== null;
}

function readFlurrySettings(resolvedSysroot) {
  const cfg = vscode.workspace.getConfiguration("flurry");
  const sysroot = cfg.get("anar.sysroot", "") || resolvedSysroot || "";
  return {
    anar: {
      enable: cfg.get("anar.enable", true),
      path: cfg.get("anar.path", ""),
      sysroot,
    },
    diagnostics: {
      ignoreNameResolutionErrors: cfg.get("diagnostics.ignoreNameResolutionErrors", false),
    },
    format: {
      enable: cfg.get("format.enable", true),
      timeoutMs: cfg.get("format.timeoutMs", 5000),
    },
  };
}

function buildClientCapabilities() {
  return {
    workspace: {
      workspaceFolders: true,
      workspaceEdit: { documentChanges: true },
      configuration: true,
      didChangeConfiguration: { dynamicRegistration: false },
      didChangeWatchedFiles: { dynamicRegistration: true, relativePatternSupport: true },
    },
    textDocument: {
      synchronization: {
        didSave: true,
      },
      hover: { contentFormat: ["markdown", "plaintext"] },
      completion: {
        completionItem: {
          snippetSupport: true,
          documentationFormat: ["markdown", "plaintext"],
        },
      },
      signatureHelp: {
        signatureInformation: {
          documentationFormat: ["markdown", "plaintext"],
          parameterInformation: { labelOffsetSupport: true },
        },
      },
      definition: { linkSupport: false },
      declaration: { linkSupport: false },
      typeDefinition: { linkSupport: false },
      implementation: { linkSupport: false },
      selectionRange: {},
      inlayHint: {},
      codeAction: { codeActionLiteralSupport: { codeActionKind: { valueSet: ["quickfix"] } } },
      references: {},
      documentHighlight: {},
      documentSymbol: { hierarchicalDocumentSymbolSupport: true },
      formatting: {},
      rename: { prepareSupport: true },
      foldingRange: {},
      publishDiagnostics: { relatedInformation: true },
      semanticTokens: {
        requests: { full: true },
        tokenTypes: DEFAULT_TOKEN_TYPES,
        tokenModifiers: DEFAULT_TOKEN_MODIFIERS,
        formats: ["relative"],
      },
    },
  };
}

function isFlurryDocument(doc) {
  return Boolean(doc && doc.languageId === LANGUAGE_ID && doc.uri.scheme === "file");
}

function toLspPosition(pos) {
  return { line: pos.line, character: pos.character };
}

function toLspRange(range) {
  return {
    start: toLspPosition(range.start),
    end: toLspPosition(range.end),
  };
}

function toTextDocumentPosition(doc, pos) {
  return {
    textDocument: { uri: doc.uri.toString() },
    position: toLspPosition(pos),
  };
}

function fromLspPosition(pos) {
  return new vscode.Position(pos.line || 0, pos.character || 0);
}

function fromLspRange(range) {
  return new vscode.Range(fromLspPosition(range.start), fromLspPosition(range.end));
}

function fromLspLocations(res) {
  if (!res) {
    return null;
  }
  const arr = Array.isArray(res) ? res : [res];
  return arr
    .filter((loc) => loc && (loc.uri || loc.targetUri))
    .map((loc) => {
      if (loc.targetUri) {
        return new vscode.Location(
          vscode.Uri.parse(loc.targetUri),
          fromLspRange(loc.targetSelectionRange || loc.targetRange)
        );
      }
      return new vscode.Location(vscode.Uri.parse(loc.uri), fromLspRange(loc.range));
    });
}

function fromLspCompletionItem(raw) {
  const item = new vscode.CompletionItem(
    raw.label,
    fromLspCompletionKind(raw.kind)
  );
  if (raw.detail) {
    item.detail = raw.detail;
  }
  if (raw.documentation) {
    item.documentation =
      typeof raw.documentation === "string"
        ? raw.documentation
        : new vscode.MarkdownString(raw.documentation.value || "");
  }
  if (raw.sortText) {
    item.sortText = raw.sortText;
  }
  if (raw.filterText) {
    item.filterText = raw.filterText;
  }
  if (raw.insertText) {
    item.insertText =
      raw.insertTextFormat === 2
        ? new vscode.SnippetString(raw.insertText)
        : raw.insertText;
  }
  return item;
}

function fromLspDocumentSymbol(raw) {
  const range = fromLspRange(raw.range);
  const selRange = raw.selectionRange ? fromLspRange(raw.selectionRange) : range;
  const sym = new vscode.DocumentSymbol(
    raw.name || "<unnamed>",
    raw.detail || "",
    fromLspSymbolKind(raw.kind),
    range,
    selRange
  );
  if (Array.isArray(raw.children)) {
    sym.children = raw.children.map(fromLspDocumentSymbol);
  }
  return sym;
}

function fromLspCompletionKind(lspKind) {
  // LSP CompletionItemKind is 1-based, while vscode.CompletionItemKind is 0-based (`lspKind - 1`).
  if (typeof lspKind === "number" && lspKind >= 1 && lspKind <= 25) {
    return lspKind - 1;
  }
  return vscode.CompletionItemKind.Text;
}

function fromLspSymbolKind(lspKind) {
  // LSP SymbolKind is 1-based (`File = 1`), while vscode.SymbolKind is 0-based (`File = 0`).
  if (typeof lspKind === "number" && lspKind >= 1 && lspKind <= 26) {
    return lspKind - 1;
  }
  return vscode.SymbolKind.Variable;
}

function updateStatusBar(text, tooltip) {
  if (!statusBarItem) {
    return;
  }
  statusBarItem.text = text;
  statusBarItem.tooltip = tooltip;
}

function logLine(line) {
  if (outputChannel) {
    outputChannel.appendLine(line);
  }
}

module.exports = {
  activate,
  deactivate,
  isLegacyAnarBinary,
  resolveLunaBinary,
  serverArguments,
  launchArguments,
  resolveSysroot,
  isNameResolutionDiagnostic,
  filterLspDiagnostics,
};

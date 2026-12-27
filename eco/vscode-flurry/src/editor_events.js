"use strict";

// Retain creation/deletion order, including the replacement pattern emitted
// by editors that rename a temporary file over the previous document.
function watchedFiles(getClient, timers = globalThis) {
  let owner;
  let changes = [];
  let quiet;
  let deadline;

  function dispose() {
    timers.clearTimeout(quiet);
    timers.clearTimeout(deadline);
    quiet = deadline = owner = undefined;
    changes = [];
  }

  function flush() {
    const client = owner;
    const batch = changes;
    dispose();
    if (client && client === getClient() && client.isRunning()) {
      client.sendNotification("workspace/didChangeWatchedFiles", { changes: batch });
    }
  }

  function push(uri, type) {
    const client = getClient();
    if (owner !== client) dispose();
    if (!client || !client.isRunning()) return;
    if (!owner) {
      owner = client;
      deadline = timers.setTimeout(flush, 200);
    }
    changes.push({ uri, type });
    timers.clearTimeout(quiet);
    quiet = timers.setTimeout(flush, 50);
  }

  return { dispose, flush, push };
}

function currentDiagnostics(params, documents) {
  if (!Number.isInteger(params.version)) return true;
  const doc = documents.find((item) => item.uri.toString() === params.uri);
  return Boolean(doc && doc.version === params.version);
}

// Per-client registrations are disposed on exit or restart. Keep a single
// debounce queue for static workspace globs and dynamic include paths.
function watcherRegistrations(vscode, notify) {
  const active = new Map();

  function makeWatcher({ globPattern, kind = 7 }) {
    const pattern = typeof globPattern === "string" ? globPattern : new vscode.RelativePattern(
      vscode.Uri.parse(typeof globPattern.baseUri === "string"
        ? globPattern.baseUri : globPattern.baseUri.uri),
      globPattern.pattern
    );
    const watcher = vscode.workspace.createFileSystemWatcher(
      pattern, !(kind & 1), !(kind & 2), !(kind & 4)
    );
    watcher.onDidCreate((uri) => notify(uri, 1));
    watcher.onDidChange((uri) => notify(uri, 2));
    watcher.onDidDelete((uri) => notify(uri, 3));
    return watcher;
  }

  function remove(id) {
    const watches = active.get(id);
    if (!watches) return;
    active.delete(id);
    for (const watch of watches) watch.dispose();
  }

  function request(method, params) {
    if (method === "client/registerCapability") {
      const pending = new Map();
      try {
        for (const entry of params.registrations) {
          if (entry.method !== "workspace/didChangeWatchedFiles") {
            throw new Error(`Unsupported registration ${entry.method}`);
          }
          if (pending.has(entry.id) || active.has(entry.id)) {
            throw new Error("Duplicate watcher registration");
          }
          const watches = [];
          pending.set(entry.id, watches);
          for (const watcher of entry.registerOptions.watchers) {
            watches.push(makeWatcher(watcher));
          }
        }
      } catch (error) {
        for (const watches of pending.values()) {
          for (const watch of watches) watch.dispose();
        }
        throw error;
      }
      for (const [id, watches] of pending) active.set(id, watches);
    } else if (method === "client/unregisterCapability") {
      for (const entry of params.unregisterations) {
        if (entry.method === "workspace/didChangeWatchedFiles") remove(entry.id);
      }
    }
  }

  return {
    request,
    dispose() {
      for (const id of active.keys()) remove(id);
    },
  };
}

module.exports = { watchedFiles, currentDiagnostics, watcherRegistrations };

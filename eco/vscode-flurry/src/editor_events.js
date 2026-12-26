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

module.exports = { watchedFiles, currentDiagnostics };

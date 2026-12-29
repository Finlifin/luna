"use strict";

const { spawn } = require("child_process");
const { EventEmitter } = require("events");

const HEADER_DELIMITER = Buffer.from("\r\n\r\n", "ascii");

const ERR_CANCELLED = -32800;
const ERR_TIMED_OUT = -32801;

/**
 * Zero-dependency JSON-RPC 2.0 `Content-Length` stdio client for `luna lsp`.
 */
class LspClient extends EventEmitter {
  /**
   * @param {object} options
   * @param {string} options.command
   * @param {string[]} [options.args]
   * @param {string} [options.cwd]
   * @param {NodeJS.ProcessEnv} [options.env]
   * @param {(line: string) => void} [options.logger]
   * @param {() => string} [options.getTraceLevel]
   * @param {(method: string, params: object) => void} [options.handleServerRequest]
   */
  constructor(options) {
    super();
    this.command = options.command;
    this.handleServerRequest = options.handleServerRequest;
    this.args = Array.isArray(options.args) ? options.args : ["--stdio"];
    this.cwd = options.cwd || process.cwd();
    this.env = options.env || process.env;
    this.logger = typeof options.logger === "function" ? options.logger : () => {};
    this.getTraceLevel =
      typeof options.getTraceLevel === "function" ? options.getTraceLevel : () => "off";

    this.proc = null;
    this.nextId = 1;
    this.pending = new Map();
    this._resetFrame();
    this.stopping = false;
    this.serverCapabilities = null;
    this.serverInfo = null;
  }

  isRunning() {
    return Boolean(this.proc && !this.proc.killed && this.proc.exitCode === null);
  }

  start() {
    if (this.proc) {
      return;
    }
    this.stopping = false;
    this._resetFrame();

    const child = spawn(this.command, this.args, {
      cwd: this.cwd,
      env: this.env,
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.proc = child;

    if (child.stdin) {
      child.stdin.on("error", (err) => {
        if (!this.stopping) {
          this.logger(`[luna lsp stdin error] ${err.message}`);
        }
      });
    }

    child.stdout.on("data", (chunk) => {
      this._onStdoutData(chunk);
    });

    child.stderr.on("data", (chunk) => {
      const text = chunk.toString("utf8").trimEnd();
      if (text) {
        this.logger(`[luna lsp stderr] ${text}`);
      }
    });

    child.on("error", (err) => {
      this.logger(`[luna lsp process error] ${err.message}`);
      this._rejectAllPending(err);
      this.emit("error", err);
    });

    child.on("exit", (code, signal) => {
      const wasStopping = this.stopping;
      this.proc = null;
      this._rejectAllPending(
        new Error(`luna lsp exited (code=${code}, signal=${signal || "none"})`)
      );
      this.emit("exit", { code, signal, intentional: wasStopping });
    });
  }

  /**
   * Perform the LSP `initialize` + `initialized` handshake.
   * @param {object} params
   * @param {number} [timeoutMs]
   * @returns {Promise<object>}
   */
  async initialize(params, timeoutMs = 15000) {
    this.start();
    const result = await this.sendRequest("initialize", params, undefined, timeoutMs);
    this.serverCapabilities = (result && result.capabilities) || {};
    this.serverInfo = (result && result.serverInfo) || null;
    this.sendNotification("initialized", {});
    return result;
  }

  /**
   * Send a JSON-RPC request, optionally bound to a VS Code CancellationToken and/or timeout.
   * Cancellation and timeout settle the returned Promise immediately so callers (such as
   * VS Code format-on-save) can never hang waiting on a slow or backlogged server.
   *
   * @param {string} method
   * @param {any} params
   * @param {{ isCancellationRequested?: boolean, onCancellationRequested?: (cb: () => void) => { dispose?: () => void } }} [token]
   * @param {number} [timeoutMs]
   * @returns {Promise<any>}
   */
  sendRequest(method, params, token, timeoutMs) {
    if (!this.isRunning()) {
      return Promise.reject(new Error("luna lsp language server is not running"));
    }
    if (token && token.isCancellationRequested) {
      return Promise.reject(createCancelledError());
    }

    const id = this.nextId++;
    const payload = {
      jsonrpc: "2.0",
      id,
      method,
      params: params === undefined ? null : params,
    };

    return new Promise((resolve, reject) => {
      let settled = false;
      let cancelDisposable = null;
      let timer = null;

      const cleanup = () => {
        if (cancelDisposable && typeof cancelDisposable.dispose === "function") {
          try {
            cancelDisposable.dispose();
          } catch (_) {
            // Ignore disposal failure
          }
          cancelDisposable = null;
        }
        if (timer !== null) {
          clearTimeout(timer);
          timer = null;
        }
      };

      const finishResolve = (value) => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        resolve(value);
      };

      const finishReject = (err) => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        reject(err);
      };

      if (token && typeof token.onCancellationRequested === "function") {
        cancelDisposable = token.onCancellationRequested(() => {
          if (this.pending.delete(id)) {
            this.sendNotification("$/cancelRequest", { id });
          }
          finishReject(createCancelledError());
        });
      }

      if (typeof timeoutMs === "number" && timeoutMs > 0) {
        timer = setTimeout(() => {
          if (this.pending.delete(id)) {
            this.sendNotification("$/cancelRequest", { id });
          }
          finishReject(createTimeoutError(method, timeoutMs));
        }, timeoutMs);
        if (typeof timer.unref === "function") {
          timer.unref();
        }
      }

      this.pending.set(id, {
        method,
        resolve: finishResolve,
        reject: finishReject,
      });

      this._traceOutgoing("request", method, id, params);
      if (!this._writeMessage(payload)) {
        this.pending.delete(id);
        finishReject(new Error("failed to write LSP request to luna lsp stdin"));
      }
    });
  }

  /**
   * Send a JSON-RPC notification.
   * @param {string} method
   * @param {any} params
   */
  sendNotification(method, params) {
    if (!this.isRunning()) {
      return;
    }
    const payload = {
      jsonrpc: "2.0",
      method,
      params: params === undefined ? {} : params,
    };
    this._traceOutgoing("notification", method, null, params);
    this._writeMessage(payload);
  }

  /**
   * Gracefully shut down `luna lsp` via `shutdown` + `exit`, falling back to SIGTERM/SIGKILL.
   * @param {number} [timeoutMs]
   * @returns {Promise<void>}
   */
  async stop(timeoutMs = 2000) {
    if (!this.proc) {
      return;
    }
    this.stopping = true;
    const child = this.proc;

    const exitPromise = new Promise((resolve) => {
      if (child.exitCode !== null || child.killed) {
        resolve();
        return;
      }
      child.once("exit", () => resolve());
    });

    try {
      await this.sendRequest("shutdown", null, undefined, timeoutMs);
      this.sendNotification("exit", null);
    } catch (_) {
      try {
        child.kill();
      } catch (_) {
        // Ignore kill error on already exited child.
      }
    }

    await Promise.race([
      exitPromise,
      new Promise((resolve) => {
        const t = setTimeout(() => {
          if (child.exitCode === null && !child.killed) {
            try {
              child.kill("SIGKILL");
            } catch (_) {
              // Ignore
            }
          }
          resolve();
        }, timeoutMs);
        if (typeof t.unref === "function") {
          t.unref();
        }
      }),
    ]);
    this.proc = null;
  }

  _writeMessage(obj) {
    if (!this.proc || !this.proc.stdin || this.proc.stdin.destroyed || !this.proc.stdin.writable) {
      return false;
    }
    try {
      const body = Buffer.from(JSON.stringify(obj), "utf8");
      const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii");
      this.proc.stdin.write(Buffer.concat([header, body]));
      return true;
    } catch (err) {
      this.logger(`[luna lsp write error] ${err.message}`);
      return false;
    }
  }

  _resetFrame() {
    this.header = Buffer.alloc(0);
    this.bodyParts = [];
    this.remaining = null;
  }

  _onStdoutData(chunk) {
    // Retain slices of incomplete bodies. Concatenating the accumulated
    // prefix for each pipe read copies a multi-MiB token list quadratically.
    while (chunk.length) {
      if (this.remaining === null) {
        const input = this.header.length ? Buffer.concat([this.header, chunk]) : chunk;
        const end = input.indexOf(HEADER_DELIMITER);
        if (end === -1) {
          this.header = input;
          return;
        }
        this.header = Buffer.alloc(0);
        const header = input.subarray(0, end).toString("ascii");
        chunk = input.subarray(end + HEADER_DELIMITER.length);
        const length = parseContentLength(header);
        if (length === null || length < 0) {
          this.logger(`[luna lsp protocol error] invalid LSP header: ${JSON.stringify(header)}`);
          continue;
        }
        this.remaining = length;
      }

      const take = Math.min(chunk.length, this.remaining);
      if (take) this.bodyParts.push(chunk.subarray(0, take));
      this.remaining -= take;
      if (this.remaining) return;
      chunk = chunk.subarray(take);
      const body = this.bodyParts.length === 1 ? this.bodyParts[0] : Buffer.concat(this.bodyParts);
      this._resetFrame();
      const rawBody = body.toString("utf8");
      let msg;
      try {
        msg = JSON.parse(rawBody);
      } catch (err) {
        this.logger(`[luna lsp protocol error] invalid JSON payload: ${err.message}`);
        continue;
      }
      this._dispatchMessage(msg);
    }
  }

  _dispatchMessage(msg) {
    if (!msg || typeof msg !== "object") {
      return;
    }

    // Response to an outgoing request
    if (Object.prototype.hasOwnProperty.call(msg, "id") && !msg.method) {
      const entry = this.pending.get(msg.id);
      if (!entry) {
        return;
      }
      this.pending.delete(msg.id);
      this._traceIncoming("response", entry.method, msg.id, msg.error || msg.result);
      if (msg.error) {
        const err = new Error(msg.error.message || "LSP request failed");
        err.code = msg.error.code;
        err.data = msg.error.data;
        entry.reject(err);
      } else {
        entry.resolve(msg.result);
      }
      return;
    }

    // Server-initiated request
    if (Object.prototype.hasOwnProperty.call(msg, "id") && typeof msg.method === "string") {
      this._traceIncoming("server-request", msg.method, msg.id, msg.params);
      try {
        if (this.handleServerRequest) this.handleServerRequest(msg.method, msg.params);
        this._writeMessage({ jsonrpc: "2.0", id: msg.id, result: null });
      } catch (error) {
        this._writeMessage({
          jsonrpc: "2.0",
          id: msg.id,
          error: { code: -32602, message: error.message },
        });
      }
      return;
    }

    // Server notification
    if (typeof msg.method === "string") {
      this._traceIncoming("notification", msg.method, null, msg.params);
      this.emit("notification", msg.method, msg.params);
      this.emit(`notification:${msg.method}`, msg.params);
    }
  }

  _rejectAllPending(err) {
    for (const [, entry] of this.pending) {
      entry.reject(err);
    }
    this.pending.clear();
  }

  _traceOutgoing(kind, method, id, params) {
    const level = this.getTraceLevel();
    if (level === "off") {
      return;
    }
    const suffix = id !== null ? ` #${id}` : "";
    if (level === "verbose") {
      this.logger(`-> [${kind}] ${method}${suffix} ${safeJson(params)}`);
    } else {
      this.logger(`-> [${kind}] ${method}${suffix}`);
    }
  }

  _traceIncoming(kind, method, id, payload) {
    const level = this.getTraceLevel();
    if (level === "off") {
      return;
    }
    const suffix = id !== null ? ` #${id}` : "";
    if (level === "verbose") {
      this.logger(`<- [${kind}] ${method}${suffix} ${safeJson(payload)}`);
    } else {
      this.logger(`<- [${kind}] ${method}${suffix}`);
    }
  }
}

function parseContentLength(headerText) {
  const lines = headerText.split("\r\n");
  for (const line of lines) {
    const colon = line.indexOf(":");
    if (colon === -1) {
      continue;
    }
    const key = line.slice(0, colon).trim().toLowerCase();
    if (key === "content-length") {
      const value = Number.parseInt(line.slice(colon + 1).trim(), 10);
      return Number.isFinite(value) ? value : null;
    }
  }
  return null;
}

function createCancelledError() {
  const err = new Error("Request cancelled");
  err.code = ERR_CANCELLED;
  return err;
}

function createTimeoutError(method, timeoutMs) {
  const err = new Error(`LSP request '${method}' timed out after ${timeoutMs}ms`);
  err.code = ERR_TIMED_OUT;
  return err;
}

function safeJson(val) {
  try {
    return JSON.stringify(val);
  } catch (_) {
    return "[unserializable]";
  }
}

module.exports = {
  LspClient,
  parseContentLength,
  ERR_CANCELLED,
  ERR_TIMED_OUT,
};

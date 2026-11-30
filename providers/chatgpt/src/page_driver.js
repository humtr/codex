// Clean-room greenfield page driver for the official Linux ChatGPT Desktop app.
//
// Injected into the ChatGPT renderer page via CDP Runtime.evaluate.
// Zero app file modification; zero legacy app_bridge.js / DDPE / MCP coupling;
// zero hardcoded chunk hashes or minified symbol names; zero DOM clicking or
// computer-use automation.
//
// Architecture:
// - Authenticated REST reads/mutations:
//     * On `app://-` (Electron ChatGPT Desktop): native `connect-app-host`
//       MessageChannel (`services.httpFetch` with `X-OpenAI-Attach-Auth: 1`).
//     * On `https://` (web / unit tests): same-origin `fetch("/backend-api/...")`.
// - Programmatic turn execution / streaming / cancellation:
//     * Dynamically discovers the app's own internal CompletionClient
//       (`startCompletionStream`, `cancelStream`, `stopCompletion`) via the live
//       React Fiber `scope` and standard Rspack `__webpack_require__` export —
//       operating directly in-process independent of onboarding screens, modals,
//       tutorials, or active UI view.
// Never reads or returns cookies/auth tokens; never synthesizes private reasoning.
(() => {
  if (globalThis.__termuxChatGptDriver) {
    return { installed: true };
  }

  const DEFAULT_LIMIT = 20;
  const MAX_TEXT_CHARS = 65536;
  const MAX_RESPONSE_BYTES = 8 * 1024 * 1024;

  function truncate(str, limit = MAX_TEXT_CHARS) {
    if (typeof str !== "string") return "";
    return str.length > limit ? str.slice(0, limit) : str;
  }

  function newUuid() {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
    return "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
      const r = (Math.random() * 16) | 0;
      return (c === "x" ? r : (r & 0x3) | 0x8).toString(16);
    });
  }

  function decodeUtf8Chunks(chunks) {
    let total = 0;
    for (const c of chunks) total += c.byteLength;
    const merged = new Uint8Array(total);
    let offset = 0;
    for (const c of chunks) {
      merged.set(c, offset);
      offset += c.byteLength;
    }
    return new TextDecoder("utf-8", { fatal: false }).decode(merged);
  }

  function toUint8Array(val) {
    if (Array.isArray(val) && val[0] === "bytes") {
      return toUint8Array(val[1]);
    }
    if (val instanceof Uint8Array) return val;
    if (ArrayBuffer.isView(val)) {
      return new Uint8Array(val.buffer, val.byteOffset, val.byteLength);
    }
    if (val instanceof ArrayBuffer) return new Uint8Array(val);
    if (typeof val === "string") return new TextEncoder().encode(val);
    return null;
  }

  // Minimal Cap'n Web client for Electron's `connect-app-host` MessagePort
  // `services.httpFetch` service.
  class AppHostHttpClient {
    constructor() {
      this.port = null;
      this.nextImportId = 1;
      this.nextExportId = 1;
      this.pendingPulls = new Map();
      this.pipes = new Map();
      this.closed = false;
      this.everReceived = false;
    }

    ensureConnected() {
      if (this.port && !this.closed) return;
      if (typeof MessageChannel !== "function" || typeof window.postMessage !== "function") {
        throw new Error("connect-app-host MessageChannel unavailable");
      }
      const { port1, port2 } = new MessageChannel();
      this.port = port1;
      this.closed = false;
      this.everReceived = false;
      this.nextImportId = 1;
      this.nextExportId = 1;
      this.pendingPulls.clear();
      this.pipes.clear();

      port1.onmessage = (ev) => this._onMessage(ev.data);
      port1.onmessageerror = () => this._failAll("app_host_port_message_error");
      port1.start();

      const targetOrigin =
        window.location && window.location.origin && window.location.origin !== "null"
          ? window.location.origin
          : "*";
      window.postMessage({ type: "connect-app-host", port: port2 }, targetOrigin, [port2]);
    }

    _failAll(reason) {
      this.closed = true;
      try {
        if (this.port) this.port.close();
      } catch (_) {}
      this.port = null;
      for (const [, p] of this.pendingPulls) p.reject(new Error(reason));
      this.pendingPulls.clear();
      for (const [, pipe] of this.pipes) pipe.reject(new Error(reason));
      this.pipes.clear();
    }

    _allocPipe() {
      const id = this.nextExportId++;
      let resolve;
      let reject;
      const done = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
      });
      const pipeState = {
        chunks: [],
        bytes: 0,
        settled: false,
        done,
        resolve: (v) => {
          const p = this.pipes.get(id);
          if (p && !p.settled) {
            p.settled = true;
            resolve(v);
          }
        },
        reject: (e) => {
          const p = this.pipes.get(id);
          if (p && !p.settled) {
            p.settled = true;
            reject(e);
          }
        },
      };
      // A stream may fail before the HTTP response metadata is delivered.
      // Mark the rejection handled until fetch() attaches its Promise.race.
      pipeState.done.catch(() => {});
      this.pipes.set(id, pipeState);
      return id;
    }

    _onMessage(msg) {
      if (msg == null) {
        this._failAll("app_host_port_closed");
        return;
      }
      this.everReceived = true;
      if (!Array.isArray(msg) || msg.length === 0) return;
      const tag = msg[0];
      if (tag === "pipe") {
        this._allocPipe();
        return;
      }
      if (tag === "stream" || tag === "push") {
        const expId = this.nextExportId++;
        const expr = msg[1];
        if (
          Array.isArray(expr) &&
          expr[0] === "pipeline" &&
          typeof expr[1] === "number" &&
          Array.isArray(expr[2])
        ) {
          const pipe = this.pipes.get(expr[1]);
          const method = expr[2][0];
          const args = Array.isArray(expr[3]) ? expr[3] : [];
          if (pipe) {
            if (method === "write") {
              const bytes = toUint8Array(args[0]);
              if (bytes) {
                if (pipe.bytes + bytes.byteLength > MAX_RESPONSE_BYTES) {
                  pipe.reject(new Error("response_too_large"));
                  pipe.chunks = [];
                } else {
                  pipe.chunks.push(bytes);
                  pipe.bytes += bytes.byteLength;
                }
              }
            } else if (method === "close" || method === "abort") {
              pipe.resolve(decodeUtf8Chunks(pipe.chunks));
              pipe.chunks = [];
            }
          }
        }
        if (tag === "stream" && this.port) {
          this.port.postMessage(["resolve", expId, undefined]);
        }
        return;
      }
      if (tag === "pull") {
        const expId = msg[1];
        if (typeof expId === "number" && this.port) {
          this.port.postMessage(["resolve", expId, undefined]);
        }
        return;
      }
      if (tag === "resolve" || tag === "reject") {
        const impId = msg[1];
        const pending = this.pendingPulls.get(impId);
        if (!pending) return;
        this.pendingPulls.delete(impId);
        if (tag === "resolve") {
          pending.resolve(msg[2]);
        } else {
          const errVal = msg[2];
          const errMsg =
            Array.isArray(errVal) && errVal[0] === "error"
              ? String(errVal[2] || errVal[1] || "rpc_rejected")
              : String(errVal || "rpc_rejected");
          pending.reject(new Error(errMsg));
        }
        return;
      }
      if (tag === "abort") {
        this._failAll("app_host_rpc_aborted");
      }
    }

    async fetch(path, options = {}, timeoutMs = 15000) {
      this.ensureConnected();
      const reqId = newUuid();
      const method = (options.method || "GET").toUpperCase();
      const headers = {
        "X-OpenAI-Attach-Auth": "1",
        Accept: "application/json",
        ...(options.body != null ? { "Content-Type": "application/json" } : {}),
        ...(options.headers || {}),
      };
      const init = {
        url: path,
        method,
        headers,
        returnErrorResponse: true,
      };
      if (options.body != null) {
        init.body = typeof options.body === "string" ? options.body : JSON.stringify(options.body);
      }

      const impId = this.nextImportId++;
      let timer = null;
      const rpcPromise = new Promise((resolve, reject) => {
        this.pendingPulls.set(impId, { resolve, reject });
        timer = setTimeout(() => {
          this.pendingPulls.delete(impId);
          if (!this.everReceived) {
            this._failAll("app_host_fetch_timeout");
          }
          reject(new Error("app_host_fetch_timeout"));
        }, timeoutMs);
      });

      this.port.postMessage([
        "push",
        ["pipeline", 0, ["services", "httpFetch", "fetch"], [reqId, init]],
      ]);
      this.port.postMessage(["pull", impId]);

      try {
        const resVal = await rpcPromise;
        if (this.port) {
          this.port.postMessage(["release", impId, 1]);
        }
        if (resVal && typeof resVal === "object" && "response" in resVal) {
          const respWire = resVal.response;
          // Standard Cap'n Web Response encoding: ["response", bodyExpr, { status?, statusText?, headers? }]
          // Cap'n Web omits `status` when HTTP status is 200 (default).
          if (Array.isArray(respWire) && respWire[0] === "response") {
            const bodyExpr = respWire[1];
            const meta = respWire[2] || {};
            const status = meta.status == null ? 200 : Number(meta.status);
            const headers = meta.headers || [];
            const retry_after = extractRetryAfter(headers);
            let text = "";
            if (Array.isArray(bodyExpr) && bodyExpr[0] === "readable") {
              const pipeId = bodyExpr[1];
              const pipe = this.pipes.get(pipeId);
              if (pipe) {
                let bodyTimer = null;
                try {
                  text = await Promise.race([
                    pipe.done,
                    new Promise((_, rej) => {
                      bodyTimer = setTimeout(
                        () => rej(new Error("app_host_body_timeout")),
                        timeoutMs
                      );
                    }),
                  ]);
                } finally {
                  if (bodyTimer) clearTimeout(bodyTimer);
                  this.pipes.delete(pipeId);
                }
              }
            } else if (typeof bodyExpr === "string") {
              text = bodyExpr;
            }
            let json = null;
            try {
              json = text ? JSON.parse(text) : null;
            } catch (_) {
              json = null;
            }
            return {
              ok: status >= 200 && status < 300,
              http_response_received: true,
              status,
              json,
              text: truncate(text, 4096),
              headers,
              ...(retry_after ? { retry_after } : {}),
            };
          }
          if (respWire && typeof respWire.text === "function") {
            const text = await respWire.text();
            let json = null;
            try {
              json = text ? JSON.parse(text) : null;
            } catch (_) {
              json = null;
            }
            const status = Number(respWire.status || 0);
            const retry_after = extractRetryAfter(respWire.headers);
            return {
              ok: status >= 200 && status < 300,
              http_response_received: true,
              status,
              json,
              text: truncate(text, 4096),
              ...(retry_after ? { retry_after } : {}),
            };
          }
        }
        if (resVal && typeof resVal === "object" && resVal.responseType === "error") {
          const status = Number(resVal.responseStatus ?? resVal.status ?? 0);
          const retry_after = extractRetryAfter(resVal);
          return {
            ok: false,
            status,
            json: null,
            text: truncate(String(resVal.error || resVal.errorCode || "fetch_error"), 1024),
            ...(retry_after ? { retry_after } : {}),
          };
        }
        return {
          ok: false,
          status: 0,
          json: null,
          text: truncate(`unexpected_app_host_response: ${JSON.stringify(resVal)}`, 512),
        };
      } catch (err) {
        return {
          ok: false,
          status: 0,
          json: null,
          error: err && err.message === "response_too_large" ? "response_too_large" : "app_host_fetch_failed",
          text: truncate(String(err && err.message ? err.message : err), 512),
        };
      } finally {
        if (timer) clearTimeout(timer);
      }
    }
  }

  const appHostClient = new AppHostHttpClient();
  let cachedCompletionClient = null;
  let cachedAccountId = null;
  let cachedUserId = null;
  let accountIdentityEpoch = 0;
  let cachedAccountVerifiedAt = 0;
  const ACCOUNT_CACHE_TTL_MS = 10 * 60 * 1000;
  const activeTurns = new Map(); // laneId -> turn state (supports multi-lane parallel execution)
  const cancelledLanes = new Map();
  let lastTurn = null;
  const MAX_TRACKED_TURNS = 32;
  const MAX_CONCURRENT_GENERATING = 8;

  function generatingTurns() {
    const out = [];
    for (const t of activeTurns.values()) {
      if (t && t.generating) out.push(t);
    }
    return out;
  }

  function pruneSettledTurns() {
    if (activeTurns.size <= MAX_TRACKED_TURNS) return;
    for (const [key, turn] of activeTurns.entries()) {
      if (activeTurns.size <= MAX_TRACKED_TURNS) break;
      if (!turn.generating && turn !== lastTurn) {
        activeTurns.delete(key);
      }
    }
  }

  function findTrackedTurn({ laneId, chatId, preferGenerating = true } = {}) {
    if (laneId && activeTurns.has(laneId)) {
      return activeTurns.get(laneId);
    }
    if (chatId) {
      let latestMatch = null;
      for (const t of activeTurns.values()) {
        if (t.chatId === chatId) {
          if (preferGenerating && t.generating) return t;
          latestMatch = t;
        }
      }
      return latestMatch;
    }
    if (preferGenerating) {
      const active = generatingTurns();
      if (active.length > 0) return active[active.length - 1];
    }
    return lastTurn;
  }

  function isElectronAppOrigin() {
    return Boolean(location && location.protocol === "app:");
  }

  function extractRetryAfter(source) {
    if (!source || typeof source !== "object") return null;
    if (Array.isArray(source)) {
      for (const pair of source) {
        if (Array.isArray(pair) && String(pair[0]).toLowerCase() === "retry-after") return extractRetryAfter({ "retry-after": pair[1] });
      }
    }
    const raw =
      (typeof source.get === "function" ? source.get("retry-after") || source.get("Retry-After") : null) ||
      source["retry-after"] ||
      source["Retry-After"] ||
      source.retry_after ||
      source.retryAfter ||
      (source.headers ? extractRetryAfter(source.headers) : null) ||
      (source.responseHeaders ? extractRetryAfter(source.responseHeaders) : null);
    if (raw === null || raw === undefined) return null;
    const s = String(raw).trim();
    return s && s.length <= 64 ? s : null;
  }

  let retryAfterUntil = 0;
  const DEFAULT_429_COOLDOWN_SECS = 60;

  function remainingRetryAfterSecs() {
    if (Date.now() >= retryAfterUntil) return 0;
    return Math.max(1, Math.ceil((retryAfterUntil - Date.now()) / 1000));
  }

  function noteRetryAfter(source, isRateLimited = false) {
    const retryAfter = extractRetryAfter(source);
    if (retryAfter) {
      const deadline = /^\d+$/.test(retryAfter)
        ? Date.now() + Number(retryAfter) * 1000
        : Date.parse(retryAfter);
      if (Number.isFinite(deadline)) retryAfterUntil = Math.max(retryAfterUntil, deadline);
      return retryAfter;
    }
    if (isRateLimited) {
      const deadline = Date.now() + DEFAULT_429_COOLDOWN_SECS * 1000;
      retryAfterUntil = Math.max(retryAfterUntil, deadline);
      return String(DEFAULT_429_COOLDOWN_SECS);
    }
    return null;
  }

  function requestBudget(burst, refillMs, minute, maxPaceMs = 1500, maxWaiters = 4) {
    const time = () => globalThis.performance?.now() ?? Date.now();
    let tokens = burst;
    let updated = time();
    const admitted = [];
    let waited = 0;
    let waiters = 0;
    let rejected = 0;
    const inspect = () => {
      const now = Math.max(updated, time());
      tokens = Math.min(burst, tokens + (now - updated) / refillMs);
      updated = now;
      while (admitted.length && admitted[0] <= now - 60000) admitted.shift();
      const tokenWait = (1 - tokens) * refillMs;
      const minuteWait = admitted.length >= minute ? admitted[0] + 60000 - now : 0;
      return { now, tokenWait, minuteWait, wait: Math.max(tokenWait, minuteWait) };
    };
    const reject = (wait) => {
      rejected++;
      return {
        ok: false,
        state: "error",
        status: 0,
        error: "local_rate_limit",
        json: null,
        text: "AppHost request budget exhausted",
        retry_after: String(Math.ceil(wait / 1000)),
      };
    };
    const take = () => {
      const { now, wait } = inspect();
      if (wait > 0) return reject(wait);
      tokens--;
      admitted.push(now);
      return null;
    };
    const acquire = async (isCancelled = null) => {
      const { now, minuteWait, wait } = inspect();
      if (wait <= 0) {
        if (isCancelled && isCancelled()) return { state: "stopped", cancelled: true };
        tokens--;
        admitted.push(now);
        return null;
      }
      if (minuteWait <= 0 && wait <= maxPaceMs && waiters < maxWaiters) {
        waiters++;
        waited++;
        try {
          await new Promise((resolve) => setTimeout(resolve, Math.ceil(wait)));
        } finally {
          waiters--;
        }
        if (isCancelled && isCancelled()) return { state: "stopped", cancelled: true };
        return take();
      }
      return reject(wait);
    };
    return {
      take,
      acquire,
      status: () => ({ burst, refill_per_sec: 1000 / refillMs, per_minute: minute, waited, rejected }),
    };
  }

  // Cold account/project and final readiness checks can consume the read burst.
  // Allow one full refill, without borrowing tokens or changing the minute cap.
  const readBudget = requestBudget(5, 2000, 25, 2000);
  const sendBudget = requestBudget(3, 5000, 10);
  const conversationReads = new Map();
  const accountCheckPath = "/accounts/check/v4-2023-04-27";
  let accountCheck;
  let accountCheckPending;

  function apiFetch(path, options = {}, timeoutMs = 15000) {
    const method = (options.method || "GET").toUpperCase();
    const exempt = path === "/me" || path === "/stop_conversation";
    if (!exempt && Date.now() < retryAfterUntil) {
      return Promise.resolve({
        ok: false, status: 429, error: "backend_http_429", json: null,
        text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()), pre_effect: true,
      });
    }
    const unscopedGet = method === "GET" && !options.headers && options.body == null;
    const cachedAccountCheck = unscopedGet && path === accountCheckPath;
    if (cachedAccountCheck) {
      if (accountCheck?.until > Date.now()) return Promise.resolve(accountCheck.result);
      if (accountCheckPending) return accountCheckPending;
    }
    const coalesce = unscopedGet && /^\/conversation\/[^/]+$/.test(path);
    if (coalesce && conversationReads.has(path)) return conversationReads.get(path);
    const readOnly = method === "GET" || path === "/aip/connectors/links/list_accessible" ||
      path === "/ecosystem/call_mcp";
    const run = async () => {
      if (!exempt) {
        const limited = await (readOnly ? readBudget : sendBudget).acquire();
        if (limited) return {...limited,pre_effect:true};
        if (Date.now() < retryAfterUntil) {
          return {
            ok: false, status: 429, error: "backend_http_429", json: null,
            text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()), pre_effect: true,
          };
        }
      }
      return fetchBackend(path, options, timeoutMs);
    };
    const request = run();
    if (cachedAccountCheck) {
      accountCheckPending = request.then((result) => {
        if (result.ok) accountCheck = { until: Date.now() + 30000, result };
        return result;
      }).finally(() => { accountCheckPending = null; });
      return accountCheckPending;
    }
    if (!coalesce) return request;
    const shared = request.finally(() => conversationReads.delete(path));
    conversationReads.set(path, shared);
    return shared;
  }

  function backendFailure(res) {
    return { state: "error", error: res.error || `backend_http_${res.status}`, detail: res.text,
      ...(res.retry_after ? { retry_after: res.retry_after } : {}) };
  }

  async function fetchBackend(path, options, timeoutMs) {
    let result;
    if (isElectronAppOrigin()) {
      result = await appHostClient.fetch(path, options, timeoutMs);
    } else {
      const apiBase =
        location && location.protocol === "https:"
          ? "/backend-api"
          : "https://chatgpt.com/backend-api";
      const controller = typeof AbortController === "function" ? new AbortController() : null;
      const timer = controller ? setTimeout(() => controller.abort(), timeoutMs) : null;
      try {
        const resp = await fetch(`${apiBase}${path}`, {
          credentials: "include",
          headers: {
            "Content-Type": "application/json",
            ...(options.headers || {}),
          },
          signal: controller ? controller.signal : undefined,
          ...options,
        });
        const text = await resp.text();
        let json = null;
        try {
          json = text ? JSON.parse(text) : null;
        } catch (_) {
          json = null;
        }
        const retry_after = extractRetryAfter(resp.headers);
        result = {
          ok: resp.ok,
          http_response_received: true,
          status: resp.status,
          json,
          text: truncate(text, 4096),
          ...(retry_after ? { retry_after } : {}),
        };
      } catch (err) {
        result = {
          ok: false,
          status: 0,
          json: null,
          text: truncate(String(err && err.message ? err.message : err), 512),
        };
      } finally {
        if (timer) clearTimeout(timer);
      }
    }

    if (result && result.status === 429) {
      const ra = noteRetryAfter(result, true);
      if (ra && !result.retry_after) result.retry_after = ra;
    }
    return result;
  }

  // Dynamically discover the app's React Fiber state scope (zero minified symbol names).
  function findAppScope() {
    if (!document) return null;
    const roots = [
      document.getElementById("root"),
      document.body,
      document.querySelector("button"),
      document.querySelector("div"),
    ].filter(Boolean);

    const visited = new Set();
    const queue = [];
    for (const domNode of roots) {
      const fk = Object.keys(domNode).find(
        (k) => k.startsWith("__reactFiber") || k.startsWith("__reactContainer")
      );
      if (fk && domNode[fk]) queue.push(domNode[fk]);
    }

    let steps = 0;
    while (queue.length > 0 && steps < 1200) {
      steps++;
      const fiber = queue.shift();
      if (!fiber || visited.has(fiber)) continue;
      visited.add(fiber);

      for (let hook = fiber.memoizedState, j = 0; hook && j < 100; hook = hook.next, j++) {
        const cand = hook.memoizedState?.current ?? hook.memoizedState;
        if (
          cand &&
          typeof cand.get === "function" &&
          typeof cand.set === "function" &&
          cand.node &&
          cand.chain
        ) {
          return cand;
        }
      }
      const mp = fiber.memoizedProps?.value;
      if (mp && typeof mp.get === "function" && typeof mp.set === "function" && mp.node) {
        return mp;
      }
      if (fiber.child) queue.push(fiber.child);
      if (fiber.sibling) queue.push(fiber.sibling);
      if (fiber.return) queue.push(fiber.return);
    }
    return null;
  }

  // Dynamically obtain Rspack's standard `__webpack_require__` export from the
  // page's own module entry `<script type="module" src="...">` (zero hardcoded hashes).
  async function findWebpackRequire() {
    if (typeof globalThis.__termuxWebpackRequire === "function") {
      return globalThis.__termuxWebpackRequire;
    }
    if (!document) return null;
    const scripts = [...document.querySelectorAll('script[type="module"][src]')];
    for (const s of scripts) {
      try {
        const mod = await import(s.src);
        if (mod && typeof mod.__webpack_require__ === "function") {
          globalThis.__termuxWebpackRequire = mod.__webpack_require__;
          return mod.__webpack_require__;
        }
      } catch (_) {}
    }
    return null;
  }

  function isCompletionClient(obj) {
    return Boolean(
      obj &&
        typeof obj.startCompletionStream === "function" &&
        typeof obj.stopCompletion === "function" &&
        typeof obj.cancelStream === "function"
    );
  }

  // Dynamically discover the app's own CompletionClient by capability signature.
  // Works independently of onboarding screens, modals, or DOM layout.
  // When `waitMs > 0` (used by `sendMessage` on lazy cold boot), polls until the
  // Electron renderer finishes mounting React/Rspack.
  async function ensureCompletionClient(waitMs = 0) {
    if (isCompletionClient(globalThis.__termuxMockCompletionClient)) {
      return globalThis.__termuxMockCompletionClient;
    }
    if (isCompletionClient(cachedCompletionClient)) {
      return cachedCompletionClient;
    }

    const tryOnce = async () => {
      const scope = findAppScope();
      if (!scope) return null;
      const wpReq = await findWebpackRequire();
      if (!wpReq || !wpReq.m) return null;

      const searchLoadedModules = () => {
        for (const [modId, factory] of Object.entries(wpReq.m)) {
          if (typeof factory !== "function") continue;
          let src = "";
          try {
            src = Function.prototype.toString.call(factory);
          } catch (_) {
            continue;
          }
          if (
            !src.includes("startCompletionStream") ||
            !src.includes("stopCompletion") ||
            !src.includes("cancelStream")
          ) {
            continue;
          }
          let mod;
          try {
            mod = wpReq(modId);
          } catch (_) {
            continue;
          }
          if (!mod || typeof mod !== "object") continue;
          for (const val of Object.values(mod)) {
            if (isCompletionClient(val)) {
              cachedCompletionClient = val;
              return val;
            }
            try {
              const inst = scope.get(val);
              if (isCompletionClient(inst)) {
                cachedCompletionClient = inst;
                return inst;
              }
            } catch (_) {}
          }
        }
        return null;
      };

      let found = searchLoadedModules();
      if (found) return found;

      if (typeof wpReq.u === "function" && typeof wpReq.e === "function") {
        try {
          const entrySrc = Function.prototype.toString.call(wpReq.u);
          const chunkMatches = [...entrySrc.matchAll(/(\d+):"([0-9a-f]{8,})"/g)];
          const loadedUrls = new Set(
            typeof performance !== "undefined" && performance.getEntriesByType
              ? performance.getEntriesByType("resource").map((r) => r.name)
              : []
          );
          const orderedIds = chunkMatches
            .map((m) => Number(m[1]))
            .sort((a, b) => {
              const au = [...loadedUrls].some((u) => u.includes(`/${a}.`));
              const bu = [...loadedUrls].some((u) => u.includes(`/${b}.`));
              return Number(bu) - Number(au);
            });
          for (const cid of orderedIds.slice(0, 20)) {
            if (![...loadedUrls].some((u) => u.includes(`/${cid}.`))) break;
            try {
              await wpReq.e(cid);
            } catch (_) {}
            found = searchLoadedModules();
            if (found) return found;
          }
        } catch (_) {}
      }
      return null;
    };

    const first = await tryOnce();
    if (first || waitMs <= 0) return first;
    const deadline = Date.now() + waitMs;
    while (Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 400));
      const hit = await tryOnce();
      if (hit) return hit;
    }
    return null;
  }

  // Logical adapter intent, never a native AppHost model slug. Its
  // stock Codex TUI no-effort placeholder is decoded only at resolution.
  const FOLLOW_LATEST = "chatgpt-follow-latest";
  const EFFORT_ALIASES = new Map([
    ["none", "zero"], ["low", "min"], ["medium", "standard"], ["high", "extended"],
  ]);
  const NATIVE_EFFORT_ORDER = ["zero", "min", "standard", "extended", "xhigh", "max", "ultra"];
  const CHAT_LANES = new Set(["auto", "instant", "thinking", "thinking_mini", "pro"]);
  const MODEL_AUTHORITY_TTL_MS = 60_000;
  const modelAuthorityCache = new Map();
  const modelAuthorityPending = new Map();

  function modelToken(value) {
    return typeof value === "string" && /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$/.test(value)
      ? value : null;
  }

  function modelText(value) {
    return typeof value === "string" && value.trim() ? truncate(value.trim(), 1024) : null;
  }

  function nativeEffort(raw) {
    const token = modelToken(raw);
    if (!token) return null;
    if (token.startsWith("chatgpt-native:")) return modelToken(token.slice("chatgpt-native:".length));
    return EFFORT_ALIASES.get(token) || token;
  }

  // This is the single interpretation of AppHost capability evidence.
  // Rust receives only the normalized presentation, not a second resolver.
  // Match actual selectable model rows, not a flat list of slugs.
  function normalizeModelAuthority(raw, accountId, scope) {
    if (!raw || !Array.isArray(raw.models) ||
        !Array.isArray(raw.versions) || !Array.isArray(raw.categories) ||
        !modelToken(accountId) || !["chat", "gizmo", "merged"].includes(scope)) return null;
    const models = new Map();
    for (const m of raw.models) {
      const slug = modelToken(m?.slug);
      if (!slug || slug === FOLLOW_LATEST || models.has(slug)) return null;
      if (m.thinking_efforts != null && (!Array.isArray(m.thinking_efforts) ||
          m.thinking_efforts.some(e => !modelToken(e?.thinking_effort)))) return null;
      models.set(slug, m);
    }
    const restricted = new Set();
    for (const category of raw.categories) {
      if (category?.disabled_by_admin === true) {
        if (category.default_model) restricted.add(category.default_model);
        if (!Array.isArray(category.supported_models) && category.supported_models != null) return null;
        for (const slug of category.supported_models || []) restricted.add(slug);
      }
    }
    const disabled = new Set();
    const versions = [];
    for (const version of raw.versions) {
      if (!version || !modelToken(version.id) || !Array.isArray(version.slugs) ||
          !Array.isArray(version.intelligence_presets)) return null;
      if (version.disabled === true || version.enabled === false) {
        for (const slug of version.slugs) disabled.add(slug);
        for (const preset of version.intelligence_presets) {
          if (preset?.model_slug) disabled.add(preset.model_slug);
        }
      } else {
        versions.push(version);
      }
    }
    if (new Set(versions.map(v => v.id)).size !== versions.length) return null;
    // A slug in a disabled version may still be selectable in an enabled
    // version; apply the version restriction to its memberships, not the slug.
    for (const v of versions) {
      for (const slug of v.slugs) disabled.delete(slug);
      for (const preset of v.intelligence_presets) disabled.delete(preset?.model_slug);
    }
    const selectable = (slug) => {
      const m = models.get(slug);
      return m && !restricted.has(slug) && !disabled.has(slug) &&
        m.is_work_mode_model !== true && !m.tags?.includes?.("hidden");
    };
    const choices = new Map();
    const denied = new Set();
    const presetSlugs = new Set();
    const pairKey = (slug, effort) => JSON.stringify([slug, effort]);
    function add(slug, lane, effort, versionId, label) {
      if (!selectable(slug) || !CHAT_LANES.has(lane)) return;
      const m = models.get(slug);
      // Lane classification is supplied by the owner. A contradictory
      // declared reasoning type cannot qualify a full reasoning default.
      if (lane === "thinking" && m.reasoning_type != null && m.reasoning_type !== "reasoning") return;
      if (m.reasoning_type === "pro" && lane !== "pro") return;
      let row = choices.get(slug);
      if (!row) {
        row = { slug, title: modelText(m.title) || modelText(label) || slug,
          description: modelText(m.description),
          max_tokens: Number.isSafeInteger(m.max_tokens) && m.max_tokens > 0 ? m.max_tokens : null,
          reasoning_type: m.reasoning_type ?? null, tags: Array.isArray(m.tags) ? m.tags.filter(t => typeof t === "string") : [], lanes: [], version_ids: [],
          efforts: [], allows_no_effort: false, default_effort: null, order_known: false };
        choices.set(slug, row);
      }
      if (!row.lanes.includes(lane)) row.lanes.push(lane);
      if (versionId && !row.version_ids.includes(versionId)) row.version_ids.push(versionId);
      if (effort === null) row.allows_no_effort = true;
      else if (modelToken(effort) && !row.efforts.includes(effort)) row.efforts.push(effort);
    }
    // First collect negative restrictions; a positive capability declaration
    // must not overwrite an explicitly unavailable preset.
    for (const version of versions) {
      for (const p of version.intelligence_presets) {
        if (!p || !modelToken(p.model_slug)) continue;
        presetSlugs.add(p.model_slug);
        if (p.preset_type != null && p.preset_type !== "available") {
          denied.add(pairKey(p.model_slug, p.thinking_effort ?? null));
        }
      }
    }
    // The app uses the explicit latest group, otherwise server version order.
    // Keep its other selectable versions visible, including older choices.
    const orderedVersions = [...versions.filter(v => v.id === "latest"),
      ...versions.filter(v => v.id !== "latest")];
    for (const version of orderedVersions) {
      for (const p of version.intelligence_presets) {
        if (!p || !modelToken(p.model_slug) || !CHAT_LANES.has(p.lane) ||
            (p.thinking_effort != null && !modelToken(p.thinking_effort)) ||
            denied.has(pairKey(p.model_slug, p.thinking_effort ?? null))) continue;
        add(p.model_slug, p.lane, p.thinking_effort ?? null, version.id,
          p.selected_display_title || p.title);
      }
    }
    // A category fallback is evidence of its default selectable model, not
    // proof that every raw model or supported_models entry is eligible.
    for (const c of [...raw.categories].reverse()) {
      const slug = c?.default_model;
      if (!modelToken(slug) || presetSlugs.has(slug) || choices.has(slug) ||
          c.disabled_by_admin === true || !CHAT_LANES.has(c.model_lane) ||
          !selectable(slug)) continue;
      const m = models.get(slug);
      const version = orderedVersions.find(v => v.slugs.includes(slug));
      if (c.model_lane === "instant" || c.model_lane === "auto") {
        add(slug, c.model_lane, null, version?.id, c.title);
      } else if (Array.isArray(m.thinking_efforts)) {
        for (const entry of m.thinking_efforts) {
          const effort = modelToken(entry?.thinking_effort);
          if (effort && !denied.has(pairKey(slug, effort))) {
            add(slug, c.model_lane, effort, version?.id, c.title);
          }
        }
      }
    }
    if (raw.slider_settings != null && (!Array.isArray(raw.slider_settings) ||
        raw.slider_settings.some(p => !modelToken(p?.model_slug) || !modelToken(p?.thinking_effort)))) return null;
    const sliders = raw.slider_settings || [];
    for (const row of choices.values()) {
      const m = models.get(row.slug);
      const advertised = Array.isArray(m.thinking_efforts)
        ? m.thinking_efforts.map(e => modelToken(e?.thinking_effort)).filter(Boolean) : null;
      const sliderEfforts = sliders.filter(p => p?.model_slug === row.slug)
        .map(p => modelToken(p.thinking_effort)).filter(Boolean);
      // The AppHost consumer uses model-specific thinking_efforts, or
      // available presets and slider settings when that list is absent.
      for (const e of advertised ?? sliderEfforts) {
        if (!denied.has(pairKey(row.slug, e)) && !row.efforts.includes(e)) row.efforts.push(e);
      }
      if (advertised) row.efforts = row.efforts.filter(e => advertised.includes(e));
      const efforts = row.efforts;
      if (efforts.every(e => NATIVE_EFFORT_ORDER.includes(e))) {
        efforts.sort((a, b) => NATIVE_EFFORT_ORDER.indexOf(a) - NATIVE_EFFORT_ORDER.indexOf(b));
        row.order_known = true;
      } else if (efforts.every(e => sliderEfforts.includes(e)) &&
          new Set(sliderEfforts).size === sliderEfforts.length) {
        efforts.sort((a, b) => sliderEfforts.indexOf(a) - sliderEfforts.indexOf(b));
        row.order_known = true;
      }
      if (efforts.includes(m.default_thinking_effort)) row.default_effort = m.default_thinking_effort;
    }
    const rows = [...choices.values()].filter(r => r.efforts.length || r.allows_no_effort);
    const latest = orderedVersions.flatMap(v => rows.filter(r =>
      r.version_ids.includes(v.id) && r.lanes.length === 1 && r.lanes[0] === "thinking" &&
      r.efforts.some(e => e !== "zero")))[0];
    const policy = raw.workspace_model_policy;
    return { account_id: accountId, scope, models: rows,
      latest: latest?.order_known ? { model: latest.slug,
        thinking_effort: latest.efforts.filter(e => e !== "zero").at(-1) } : null,
      workspace_policy: policy?.selection ? {
        model: modelToken(policy.selection.model),
        thinking_effort: modelToken(policy.selection.thinking_effort),
        new_thread_precedence: ["prefer_user", "prefer_policy"].includes(policy.new_thread_precedence)
          ? policy.new_thread_precedence : null,
      } : null };
  }

  async function discoverModelAuthority(accountId, scope, refresh = false) {
    if (!modelToken(accountId) || cachedAccountId !== accountId) {
      return { state: "error", error: "model_authority_account_unconfirmed" };
    }
    const epoch = accountIdentityEpoch;
    const key = JSON.stringify([accountId, scope, epoch]);
    const cached = modelAuthorityCache.get(key);
    if (!refresh && cached && cached.until > Date.now()) return cached.value;
    if (modelAuthorityPending.has(key)) return modelAuthorityPending.get(key);
    // Same authenticated request owner as native conversation dispatch.
    const request = (async () => {
      const query = "iim=false&include_icons=false&is_gizmo=" + (scope === "gizmo") +
        (scope === "merged" ? "&merged=true" : "");
      const result = await apiFetch("/models?" + query,
        { headers: { "X-OpenAI-Expected-Account-Id": accountId } });
      if (!result.ok) {
        modelAuthorityCache.delete(key);
        return backendFailure(result);
      }
      if (cachedAccountId !== accountId || accountIdentityEpoch !== epoch) return { state: "error", error: "model_authority_account_unconfirmed" };
      const authority = normalizeModelAuthority(result.json, accountId, scope);
      if (!authority || !authority.models.length) {
        modelAuthorityCache.delete(key);
        return { state: "error", error: "model_authority_unconfirmed" };
      }
      const value = { state: "ok", authority };
      // Only the current native account's scope entries survive a refresh.
      for (const other of modelAuthorityCache.keys()) {
        if (JSON.parse(other)[0] !== accountId) modelAuthorityCache.delete(other);
      }
      modelAuthorityCache.set(key, { until: Date.now() + MODEL_AUTHORITY_TTL_MS, value });
      return value;
    })().finally(() => modelAuthorityPending.delete(key));
    modelAuthorityPending.set(key, request);
    return request;
  }

  // Configured account hints and memberships are not an active workspace
  // identity. The native expected-account fence proves an otherwise
  // ambiguous user-only identity without choosing by membership order.
  function setObservedAccount(accountId, userId) {
    if (cachedAccountId !== accountId || cachedUserId !== userId) {
      accountIdentityEpoch++;
      modelAuthorityCache.clear();
    }
    cachedAccountId = accountId;
    cachedUserId = userId;
    cachedAccountVerifiedAt = accountId ? Date.now() : 0;
  }

  async function accountFromMe(me) {
    const userId = modelToken(me?.id);
    const accountId = modelToken(me?.account_id) ||
      (userId ? await verifiedNativeAccountForUser(userId) : null);
    return { accountId, userId };
  }

  // Decode an actual native no-effort option separately from a supported
  // zero-effort choice. Codex's reserved spelling carries otherwise lossy
  // native Custom efforts unchanged across its upstream serialization.
  function resolveSelection(authority, opts, binding, continuing) {
    const reject = (detail) => selectionRejected("model_selection_unconfirmed", detail);
    let requestedModel = opts.model == null ? null : modelToken(opts.model);
    let requestedEffort = opts.reasoning_effort == null ? null : modelToken(opts.reasoning_effort);
    if ((opts.model != null && !requestedModel) || (opts.reasoning_effort != null && !requestedEffort)) {
      return reject("Invalid model or effort intent");
    }
    if (requestedModel === FOLLOW_LATEST) {
      if (requestedEffort != null && requestedEffort !== "none") {
        return reject("Follow Latest is a complete selection mode, not a model with an independent effort");
      }
      requestedModel = null;
      requestedEffort = null;
    }
    const bySlug = (slug) => authority.models.find(m => m.slug === slug);
    const pref = opts.configured_selection || {};
    if ((pref.model != null && !modelToken(pref.model)) ||
        (pref.reasoning_effort != null && !modelToken(pref.reasoning_effort))) {
      return reject("Invalid configured selection");
    }
    let model = requestedModel;
    let effort = requestedEffort;
    let source = requestedModel || requestedEffort ? "explicit" : null;
    let nativeBound = false;
    const frozen=opts.frozen_retry_selection;
    if (frozen!=null) {
      if (frozen.scope!=="wire_only" || frozen.picker_verified!==false ||
          frozen.account_id!==authority.account_id || frozen.catalog_scope!==authority.scope ||
          !modelToken(frozen.model) ||
          !(frozen.thinking_effort===null || modelToken(frozen.thinking_effort))) {
        return reject("Original prepared selection authority is unconfirmed");
      }
      model=frozen.model;
      effort=frozen.thinking_effort;
      nativeBound=true;
      source="bound";
    } else if (!model) {
      if (binding) {
        model = binding.model;
        if (effort === null) {
          effort = binding.thinking_effort;
          nativeBound = true;
        }
        source ||= "bound";
      } else if (continuing) {
        return reject("Existing session selection is not established; supply an explicit current pair");
      } else {
        model = modelToken(pref.model) || authority.latest?.model;
        if (model === FOLLOW_LATEST) model = authority.latest?.model;
        if (effort === null) effort = modelToken(pref.reasoning_effort);
        source ||= pref.model || pref.reasoning_effort ? "configured" : "follow_latest";
      }
    } else if (effort === null && binding?.model === model) {
      effort = binding.thinking_effort;
      nativeBound = true;
    }
    const row = bySlug(model);
    if (!row) return reject("Requested model is not an eligible option in the current account/scope");
    let native;
    if (nativeBound) {
      native = effort;
    } else if (effort !== null) {
      if (effort === "chatgpt-no-effort" || (effort === "none" && !row.efforts.includes("zero"))) {
        native = null;
      } else {
        native = nativeEffort(effort);
        if (!native) return reject("Unsupported native effort encoding");
      }
    } else if (continuing && !binding && row.efforts.length) {
      return reject("Existing session effort is not established; supply the explicit effort");
    } else if (row.efforts.length === 0 && row.allows_no_effort) {
      native = null;
    } else if (source === "follow_latest" && authority.latest?.model === model) {
      native = authority.latest.thinking_effort;
    } else if (row.default_effort != null) {
      native = row.default_effort;
    } else if (row.order_known && row.efforts.length) {
      native = row.efforts.at(-1);
    } else {
      return reject("No authoritative default or ordered effort for this model");
    }
    if (native === null ? !row.allows_no_effort : !row.efforts.includes(native)) {
      return reject("Requested model/effort pair is not currently supported");
    }
    // A workspace policy that explicitly takes precedence cannot be
    // silently replaced by an automation default or an incompatible pin.
    const policy = authority.workspace_policy;
    if (!continuing && policy?.new_thread_precedence === "prefer_policy" &&
        ((policy.model && policy.model !== model) ||
          (policy.thinking_effort && policy.thinking_effort !== native))) {
      return reject("Workspace model policy conflicts with requested selection");
    }
    return { state: "ok", selection: {
      scope: "wire_only", model, thinking_effort: native,
      account_id: authority.account_id, catalog_scope: authority.scope,
      source: source || "explicit", picker_verified: false,
    } };
  }

  function currentChatIdFromUrl() {
    const combined = `${location?.pathname || ""} ${location?.hash || ""}`;
    const m = combined.match(/\/c\/([0-9a-fA-F-]{8,})/);
    return m ? m[1] : null;
  }

  function isOnboardingVisible() {
    return Boolean(document && document.querySelector('[data-testid="onboarding-progress-bar"]'));
  }

  function isLoginRequired() {
    const url = location?.href || "";
    if (/auth\.openai\.com|\/auth\/login/.test(url)) return true;
    return false;
  }

  // Public projection is independent of the raw native branch. All output
  // consumers use this classification; role, recipient and visibility apply
  // equally to stored messages and live events. Typed public summary fields
  // are not permission to expose raw reasoning or connector payloads.
  function publicMessageKind(msg) {
    if (!msg || typeof msg !== "object") return null;
    const meta = msg.metadata;
    if (meta?.is_visually_hidden_from_conversation ||
        meta?.is_visually_hidden_reasoning_group || meta?.is_user_visible === false ||
        meta?.summary_type === "raw_cot" ||
        (msg.channel != null && !["final", "commentary"].includes(msg.channel))) return null;
    const role = msg.author?.role;
    if (role === "assistant" || role === "tool") {
      const progress = extractMcpProgressLabel(msg);
      if (progress) return {kind:"progress", text:progress};
    }
    if ((role !== "assistant" && role !== "user") ||
        (msg.recipient != null && msg.recipient !== "all")) return null;
    const type = msg.content?.content_type;
    const reasoning = meta?.reasoning_recap_type !== "hide_all";
    if (type === "thoughts" || type === "reasoning_recap") {
      return role === "assistant" && reasoning ? {kind:type, reasoning} : null;
    }
    // Saved legacy text may omit content_type. Unknown typed payloads are not
    // interchangeable with user-visible text.
    if (type != null && type !== "text" && type !== "multimodal_text") return null;
    if (role === "user") return {kind:"user"};
    const commentary = msg.channel === "commentary" ||
      meta?.is_thinking_preamble_message === true ||
      msg.status === "finished_partial_completion" ||
      (msg.status === "finished_successfully" && msg.end_turn === false);
    return {kind:commentary ? "commentary" : "answer", reasoning};
  }

  function publicConversationMessage(kind) {
    return kind === "user" || kind === "answer" || kind === "commentary";
  }

  // Native cessation and public visibility are different facts. The same
  // terminal receipt is used by live completion and exact branch recovery;
  // neither invents public output to establish a successful native effect.
  function completedNativeMessage(msg) {
    return msg?.author?.role === "assistant" && msg.status === "finished_successfully" &&
      msg.end_turn === true && Boolean(modelToken(msg.id));
  }

  function completedPublicAnswer(msg) {
    if (publicMessageKind(msg)?.kind !== "answer" || !modelToken(msg.id) ||
        msg.status !== "finished_successfully" ||
        (msg.end_turn !== true && msg.channel !== "final")) return null;
    // Native completion and public output have independent identities. Keep
    // exact bytes, including whitespace; display-history excerpts are not a
    // source for either live publication or original-result recovery.
    return {message_id:msg.id, assistant_text:extractRawPartsText(msg) || ""};
  }

  function nativeSettlement(laneId, chatId, head, selection, state, messageId = null) {
    if (typeof laneId !== "string" || !laneId || !modelToken(chatId) || !modelToken(head) ||
        !["settled", "error", "stopped"].includes(state)) return null;
    return {state, generating:false, selection_settled:state === "settled",
      ...(state === "settled" ? {} : {terminal_turn:true}),
      ...(state === "error" ? {error:"remote_stream_failed"} : {}),
      lane_id:laneId, chat_id:chatId, remote_head:head,
      message_id:state === "settled" ? messageId : null, selection};
  }

  function extractVisibleReasoningTitles(msg) {
    const meta = msg && msg.metadata;
    if (!meta || typeof meta !== "object") return [];
    const list = Array.isArray(meta.rich_reasoning_titles)
      ? meta.rich_reasoning_titles
      : Array.isArray(meta.reasoning_titles)
        ? meta.reasoning_titles
        : null;
    const out = [];
    if (list) {
      for (const entry of list) {
        if (typeof entry === "string" && entry.trim()) {
          out.push(truncate(entry.trim()));
        }
      }
    }
    if (out.length === 0) {
      const single =
        (typeof meta.reasoning_title === "string" && meta.reasoning_title.trim()) ||
        (typeof meta.work_activity?.reasoning_title === "string" && meta.work_activity.reasoning_title.trim()) ||
        null;
      if (single) out.push(truncate(single));
    }
    return out;
  }

  function extractRawPartsText(msg) {
    const parts = Array.isArray(msg?.content?.parts) ? msg.content.parts : null;
    if (!parts) return null;
    const strs = parts.filter((p) => typeof p === "string");
    return strs.length > 0 ? strs.join("\n") : null;
  }

  function extractTextFromMessage(msg) {
    const kind = publicMessageKind(msg)?.kind;
    if (!publicConversationMessage(kind)) return null;
    const text = (extractRawPartsText(msg) || "").trim();
    if (!text) return null;
    return {
      id: msg.id || null,
      role: kind === "user" ? "user" : "assistant",
      text: truncate(text),
      create_time: msg.create_time || null,
      model: msg.metadata?.model_slug || null,
    };
  }

  function extractLinearMessages(conv, requireComplete = false) {
    const mapping = conv && conv.mapping ? conv.mapping : {};
    if (requireComplete && (!conv || typeof conv.current_node !== "string" ||
        !conv.current_node || !conv.mapping || typeof conv.mapping !== "object" ||
        Array.isArray(conv.mapping))) return null;
    const chain = [];
    let nodeId = conv && conv.current_node ? conv.current_node : null;
    const seen = new Set();
    while (nodeId && mapping[nodeId] && !seen.has(nodeId)) {
      seen.add(nodeId);
      const node = mapping[nodeId];
      if (requireComplete && (!Object.hasOwn(mapping, nodeId) ||
          typeof node !== "object" || Array.isArray(node) ||
          (node.parent != null && (typeof node.parent !== "string" || !node.parent)) ||
          (node.message != null && (typeof node.message !== "object" ||
            Array.isArray(node.message) || !node.message.author ||
            typeof node.message.author.role !== "string")))) return null;
      if (node.message) {
        const extracted = extractTextFromMessage(node.message);
        if (extracted) {
          chain.push({ ...extracted, id: extracted.id || nodeId });
        }
      }
      nodeId = node.parent || null;
    }
    if (requireComplete && nodeId) return null;
    chain.reverse();
    return chain;
  }

  // Prove the original submitted branch by identity and role, never
  // by text similarity, assistant model metadata or the newest message.
  function exactNativeBranch(conv,prepared) {
    if (!prepared || !Array.isArray(prepared.inputs) || !prepared.inputs.length ||
        !modelToken(prepared.parent_id) || !conv?.mapping) return null;
    const chain=[],seen=new Set();
    let id=conv.current_node;
    while (id && id!==prepared.parent_id) {
      if (seen.has(id) || !Object.hasOwn(conv.mapping,id)) return null;
      seen.add(id);
      const node=conv.mapping[id];
      if (!node || typeof node!=="object") return null;
      chain.push(node.message||null);
      id=node.parent;
    }
    if (id!==prepared.parent_id || !Object.hasOwn(conv.mapping,id)) return null;
    chain.reverse();
    let i=0;
    for (const msg of chain) {
      if (!msg) continue;
      const role=msg.author?.role;
      if (role==="user"||role==="developer") {
        const expected=prepared.inputs[i++];
        if (!expected || expected.id!==msg.id || expected.role!==role) return null;
      } else if (i<prepared.inputs.length && role!=="system") {
        return null;
      }
    }
    if (i!==prepared.inputs.length) return null;
    const final=chain.at(-1);
    const successful=completedNativeMessage(final);
    const answer=successful ? chain.slice().reverse().map(completedPublicAnswer).find(Boolean) : null;
    const text=answer?.assistant_text || "";
    const available=Boolean(text.trim()) && text.length<=MAX_TEXT_CHARS;
    return {successful, message_id:answer?.message_id || null,
      assistant_text:available ? text : "", output_unavailable:successful && !available};
  }

  function originalPublicAnswer(conv,head,messageId) {
    const seen=new Set();
    // The saved head is the upper bound, not necessarily the answer itself.
    // Never cross another input or substitute a later conversation result.
    for (let id=head; modelToken(id) && !seen.has(id);) {
      if (!Object.hasOwn(conv.mapping,id)) return null;
      seen.add(id);
      const node=conv.mapping[id],msg=node?.message;
      if (msg?.id===messageId) return completedPublicAnswer(msg);
      if (msg?.author?.role==="user" || msg?.author?.role==="developer") return null;
      id=node?.parent;
    }
    return null;
  }

  function extractMissedRemoteTurns(conv, afterNodeId) {
    const mapping = conv && conv.mapping ? conv.mapping : {};
    let nodeId = conv && conv.current_node ? conv.current_node : null;
    if (!nodeId || !afterNodeId || nodeId === afterNodeId) return [];
    const chain = [];
    const seen = new Set();
    let reachedAnchor = false;
    while (nodeId && mapping[nodeId] && !seen.has(nodeId)) {
      if (nodeId === afterNodeId) {
        reachedAnchor = true;
        break;
      }
      seen.add(nodeId);
      const node = mapping[nodeId];
      if (node.message) {
        const extracted = extractTextFromMessage(node.message);
        if (extracted) {
          chain.push({ ...extracted, id: extracted.id || nodeId });
        }
      }
      nodeId = node.parent || null;
    }
    if (!reachedAnchor || chain.length === 0) return [];
    chain.reverse();
    return chain;
  }

  function formatMissedRemoteTurnsCommentary(turns) {
    if (!Array.isArray(turns) || turns.length === 0) return "";
    const parts = ["[ChatGPT 앱에서 이어진 대화 동기화]"];
    for (const msg of turns) {
      const label = msg.role === "user" ? "User" : "Assistant";
      const body = typeof msg.text === "string" ? msg.text.trim() : "";
      if (!body) continue;
      parts.push(`**${label}:**\n${body}`);
    }
    if (parts.length <= 1) return "";
    return truncate(parts.join("\n\n"), 8000);
  }

  // Avoid ChatGPT backend name collisions with built-in container/runtime `exec`
  // and disambiguate same-named tools across namespaces without dropping any tool.
  // Extract a concise, secret-free progress label for server-side remote MCP
  // tool calls and completions observed in CompletionClient `onDecodedEvent`.
  function formatMcpToolName(raw) {
    if (typeof raw !== "string") return "";
    const trimmed = raw.trim();
    if (!trimmed || trimmed === "all") return "";
    const segments = trimmed.split(/[./:]/).filter(Boolean);
    if (segments.length >= 2) {
      const tail = segments[segments.length - 1];
      const server = segments.find((s) => /^Termux/i.test(s)) || segments[segments.length - 2];
      if (server && server !== tail && !/^asdk_app_/i.test(server)) {
        return `${server}.${tail}`.slice(0, 96);
      }
      return tail.slice(0, 96);
    }
    return trimmed.slice(0, 96);
  }

  function extractMcpProgressLabel(msg) {
    if (!msg || typeof msg !== "object") return null;
    const role = msg.author?.role;
    const sdk = msg.metadata?.chatgpt_sdk;
    const trm = msg.metadata?.tool_response_metadata;
    if (role === "assistant") {
      const recip = typeof msg.recipient === "string" ? msg.recipient.trim() : "";
      const isMcpRecip =
        Boolean(recip && recip !== "all") &&
        (Boolean(sdk) ||
          /termux|asdk_app_|connector|mcp/i.test(recip) ||
          recip.includes("/"));
      if (!isMcpRecip) return null;
      const name = formatMcpToolName(recip);
      return name ? `Running ${name}` : null;
    }
    if (role === "tool") {
      const nameRaw =
        (typeof msg.author?.name === "string" && msg.author.name.trim()) ||
        (typeof msg.recipient === "string" && msg.recipient !== "all" && msg.recipient.trim()) ||
        "";
      const isMcpTool =
        Boolean(sdk || trm?.mcp_tool_result || trm?.call_tool_result) ||
        /termux|asdk_app_|connector|mcp/i.test(nameRaw);
      if (!isMcpTool) return null;
      const name = formatMcpToolName(nameRaw) || "MCP tool";
      return `Completed ${name}`;
    }
    return null;
  }

  async function status(opts = {}) {
    const loginReq = isLoginRequired();
    let authState = loginReq ? "login_required" : "loading";
    let account = null;
    let models = [];
    let modelAuthority = null;
    let modelAuthorityError = null;
    let backendError = null;
    let retryAfter = null;

    if (!loginReq) {
      const me = await apiFetch("/me");
      retryAfter = me.retry_after || null;
      if (me.ok && me.json) {
        authState = "authenticated";
        const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
        const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
        const identity = await accountFromMe(me.json);
        setObservedAccount(identity.accountId, identity.userId);
        account = {
          id: me.json.id || null,
          account_id: cachedAccountId || null,
          name: me.json.name || null,
          plan: personalOrg?.title || null,
        };
      } else if (me.status === 401 || me.status === 403 || me.status === 432) {
        authState = "login_required";
      } else {
        backendError = `${me.error || `backend_http_${me.status}`}: ${truncate(me.text, 200)}`;
      }

      if (authState === "authenticated" && !opts.account_only) {
        if (cachedAccountId) {
          const discovery = await discoverModelAuthority(cachedAccountId, "chat", true);
          if (discovery.state === "ok") {
            modelAuthority = discovery.authority;
            models = modelAuthority.models.map(({slug, title, description, max_tokens, tags}) =>
              ({slug, title, description, max_tokens, tags}));
          } else {
            modelAuthorityError = discovery.error || "model_authority_unconfirmed";
            retryAfter = discovery.retry_after || retryAfter;
          }
        } else {
          modelAuthorityError = "model_authority_account_unconfirmed";
        }
      }
    }

    if (authState !== "authenticated") setObservedAccount(null, null);
    const completionClient = await ensureCompletionClient();
    const completionReady = Boolean(completionClient);
    const onboarding = isOnboardingVisible();
    const uiState =
      authState === "login_required"
        ? "login_required"
        : completionReady
          ? "ready"
          : onboarding
            ? "onboarding"
            : "loading";

    const liveTurns = generatingTurns();
    const primaryTurn = liveTurns.length > 0 ? liveTurns[liveTurns.length - 1] : lastTurn;

    const activeRetryAfter = retryAfter || (remainingRetryAfterSecs() > 0 ? String(remainingRetryAfterSecs()) : null);

    return {
      state: "ok",
      transport: isElectronAppOrigin() ? "app_host_http_fetch" : "same_origin_fetch",
      page_url:
        location && location.origin && location.origin !== "null"
          ? `${location.origin}${location.pathname}`
          : String(location && location.href ? location.href : "").split("?", 1)[0],
      auth_state: authState,
      ui_state: uiState,
      completion_ready: completionReady,
      pinned_send: true,
      selection_authority_version: 3,
      rate_limiter: { read: readBudget.status(), send: sendBudget.status() },
      onboarding_visible: onboarding,
      account,
      active_chat_id: (primaryTurn && primaryTurn.chatId) || currentChatIdFromUrl(),
      generating: liveTurns.length > 0,
      active_turn_count: liveTurns.length,
      active_turns: liveTurns.map((t) => ({
        lane_id: t.laneId,
        chat_id: t.chatId,
        project_id: t.projectId,
        model: t.model,
        started_at: t.startedAt,
      })),
      models,
      ...(modelAuthority ? { model_authority: modelAuthority } : {}),
      ...(modelAuthorityError ? { model_authority_error: modelAuthorityError } : {}),
      ...(backendError ? { backend_error: backendError } : {}),
      ...(activeRetryAfter ? { retry_after: activeRetryAfter } : {}),
    };
  }

  function updatedUnix(value) {
    if (typeof value === "number") return value >= 1e12 ? Math.floor(value / 1000) : value;
    const timestamp = typeof value === "string" ? Date.parse(value) : NaN;
    return Number.isFinite(timestamp) ? Math.floor(timestamp / 1000) : null;
  }

  async function listChats(opts = {}) {
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT));
    const offset = Math.max(0, Number(opts.cursor) || 0);
    const archived = opts.archived ? "true" : "false";
    const res = await apiFetch(
      `/conversations?offset=${offset}&limit=${limit}&order=updated&is_archived=${archived}`
    );
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    const items = Array.isArray(res.json.items) ? res.json.items : [];
    const total = Number(res.json.total || items.length);
    const nextOffset = offset + items.length;
    return {
      state: "ok",
      chats: items.map((c) => ({
        id: c.id,
        title: c.title || "",
        create_time: c.create_time || null,
        update_time: c.update_time || null,
        update_time_unix: updatedUnix(c.update_time),
        gizmo_id: c.gizmo_id || null,
      })),
      total,
      next_cursor: nextOffset < total ? String(nextOffset) : null,
    };
  }

  // One native identity boundary for scoped reads and desired-title writes.
  // An explicit rename without pins still requires a verified current pair.
  async function withPinnedIdentity(opts,operation,requireIdentity=false) {
    const pinned=opts.expected_account_id!=null||opts.expected_user_id!=null;
    if (!pinned&&!requireIdentity) return operation(null);
    let account=modelToken(opts.expected_account_id),user=modelToken(opts.expected_user_id);
    const reject=()=>({state:"error",error:requireIdentity?
      "rename_identity_unconfirmed":"pinned_read_identity_unconfirmed"});
    if (pinned&&(!account||!user)) return reject();
    const verify=async()=>{
      const me=await apiFetch("/me");
      if (!me.ok||!me.json) {
        setObservedAccount(null,null);
        // Transport/HTTP failure is not positive evidence of another user.
        return !me.ok ? backendFailure(me) : {state:"error",error:"identity_read_unavailable"};
      }
      const identity=await accountFromMe(me.json);
      setObservedAccount(identity.accountId,identity.userId);
      if (!pinned&&!account&&!user) {
        account=identity.accountId;
        user=identity.userId;
      }
      return account&&user&&identity.accountId===account&&identity.userId===user ? null : reject();
    };
    const initial=await verify();
    if (initial) return initial;
    const epoch=accountIdentityEpoch;
    const current=async()=>{
      const failure=await verify();
      return failure || (accountIdentityEpoch===epoch ? null : reject());
    };
    const result=await operation(account,current);
    if (result.state!=="ok") return result;
    const finalFailure=await current();
    if (finalFailure) return finalFailure;
    return {...result,account_id:account,user_id:user,identity_verified:true};
  }

  async function readChat(opts = {}, accountId = null) {
    if (opts.expected_account_id!=null||opts.expected_user_id!=null) {
      if (accountId!=null) return {state:"error",error:"pinned_read_identity_unconfirmed"};
      const clean={...opts,expected_account_id:null,expected_user_id:null,require_observable:true};
      return withPinnedIdentity(opts,account=>readChat(clean,account));
    }
    const tracked = findTrackedTurn({ laneId: opts.lane_id, chatId: opts.chat_id });
    const chatId = opts.chat_id || (tracked && tracked.chatId) || currentChatIdFromUrl();
    if (!chatId) {
      return { state: "error", error: "chat_id_required", detail: "no chat_id provided or active" };
    }
    const res = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`,
      accountId ? { headers: { "X-OpenAI-Expected-Account-Id": accountId } } : {});
    if (!res.ok || !res.json) return backendFailure(res);
    if (res.json.conversation_id!=null&&res.json.conversation_id!==chatId) {
      return {state:"error",error:"conversation_identity_unconfirmed"};
    }
    let messages = extractLinearMessages(res.json, opts.require_observable);
    if (!messages) return { state: "error", error: "conversation_read_unconfirmed" };
    const userTurnCount = messages.filter((message) => message.role === "user").length;
    const limit = Math.max(1, Math.min(200, Number(opts.limit) || 50));
    if (messages.length > limit) {
      messages = messages.slice(messages.length - limit);
    }
    return {
      state: "ok",
      chat_id: chatId,
      title: res.json.title || "",
      gizmo_id: res.json.gizmo_id || null,
      current_node: res.json.current_node || null,
      user_turn_count: userTurnCount,
      // The AppHost recovery consumer treats null/absent async_status and
      // UNREAD (4) as eligible for terminal recovery; STREAMING (3),
      // REALTIME (5) and REALTIME_BUSY (6) are active. Do not turn an
      // unrecognized status, including a background task, into idle.
      ...(opts.require_observable ? { remote_async_activity:
        res.json.async_status == null || res.json.async_status === 4 ? "idle" :
        [3, 5, 6].includes(res.json.async_status) ? "active" : "unknown" } : {}),
      ...(opts.recover_prepared ? {native_branch:exactNativeBranch(res.json,opts.recover_prepared)} : {}),
      ...(tracked?.chatId === chatId && tracked.error ? { local_turn_error: tracked.error.code } : {}),
      messages,
    };
  }

  // Page evidence is a projection of the Provider's durable attempt, not
  // a second admission authority. It survives a lost CDP reply in this
  // document. Missing evidence after reload can never prove no effect.
  const titleEffects = new Map();
  async function renameChat(opts = {}) {
    const {chat_id,title,title_attempt_id:attempt,title_nonce:nonce} = opts;
    const valid=typeof attempt==="string"&&/^[a-f0-9]{64}$/.test(attempt)&&typeof nonce==="string"&&/^[a-f0-9]{32}$/.test(nonce);
    const key=attempt+":"+nonce;
    if (!valid || !chat_id || !title) return {state:"error",error:"invalid_arguments"};
    const intent=JSON.stringify([chat_id,title,opts.expected_account_id??null,
      opts.expected_user_id??null,opts.strict_project===true,opts.expected_project_id??null]);
    const pending=()=>({state:"pending",error:"title_reconciliation_required",title_attempt_id:attempt,title_nonce:nonce,chat_id});
    const old=titleEffects.get(key);
    if (old) {
      if (old.intent!==intent) return {state:"error",error:"title_attempt_conflict"};
      return old.result || pending();
    }
    if (opts.observe_only===true) return pending();
    // Unresolved entries must never be evicted. Durable Provider admission
    // also prevents another attempt on this opaque conversation.
    for (const [key,value] of titleEffects) {
      if (titleEffects.size<256) break;
      if (value.result?.title_effect_settled===true) titleEffects.delete(key);
    }
    if (titleEffects.size>=256) return {state:"error",error:"title_page_capacity",pre_dispatch:true};
    const entry={intent,result:null};
    titleEffects.set(key,entry);
    let effect="not_started";
    let result;
    try {
      result=await withPinnedIdentity(opts,async(account,current)=>{
        const path=`/conversation/${encodeURIComponent(chat_id)}`;
        const headers={"X-OpenAI-Expected-Account-Id":account};
        const read=async()=>{
          const res=await apiFetch(path,{headers});
          if (!res.ok||!res.json) return backendFailure(res);
          if (res.json.conversation_id!=null&&res.json.conversation_id!==chat_id) {
            return {state:"error",error:"rename_identity_unconfirmed"};
          }
          const project=res.json.gizmo_id??null;
          if (opts.strict_project===true&&project!==(opts.expected_project_id??null)) {
            return {state:"error",error:"rename_project_mismatch"};
          }
          if (typeof res.json.title!=="string") return {state:"error",error:"rename_title_unconfirmed"};
          return {state:"ok",chat_id,title:res.json.title,gizmo_id:project};
        };
        const before=await read();
        if (before.state!=="ok") return before;
        if (before.title===title) return {...before,title_verified:true,changed:false};
        const failure=await current();
        if (failure) return failure;
        // Enter uncertainty before the actual owner invocation. A lost
        // AppHost/HTTP response is not proof that PATCH stopped.
        effect="uncertain";
        const patch=await apiFetch(path,{method:"PATCH",
          headers:{"Content-Type":"application/json",...headers},body:JSON.stringify({title})});
        // A returned success is a finished write; subsequent read failure
        // cannot make that completed invocation run again. Only explicit
        // local throttling or an actual returned refusal is terminal.
        // Transport errors, ambiguous responses and server failures stay fenced.
        if (patch.ok || patch.pre_effect===true || (patch.http_response_received===true && [400,401,403,404,405,409,413,415,422,429].includes(patch.status))) effect="finished";
        if (!patch.ok) return backendFailure(patch);
        const after=await read();
        if (after.state!=="ok") return after;
        if (after.title!==title) return {state:"error",error:"rename_title_unconfirmed"};
        return {...after,title_verified:true,changed:true};
      },true);
    } catch (_) {
      result={state:"error",error:"title_owner_unavailable"};
    }
    if (effect==="uncertain") {
      entry.result=pending();
    } else {
      entry.result={...result,title_attempt_id:attempt,title_nonce:nonce,chat_id,title_effect_settled:true,
        ...(effect==="not_started"?{pre_dispatch:true}:{})};
    }
    return entry.result;
  }

  async function listProjects(opts = {},accountId=null) {
    if (opts.expected_account_id!=null||opts.expected_user_id!=null) {
      if (accountId!=null) return {state:"error",error:"pinned_read_identity_unconfirmed"};
      const clean={...opts,expected_account_id:null,expected_user_id:null};
      return withPinnedIdentity(opts,account=>listProjects(clean,account));
    }
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT));
    const cursor = opts.cursor ? `&cursor=${encodeURIComponent(opts.cursor)}` : "";
    const res = await apiFetch(`/gizmos/snorlax/sidebar?conversations_per_gizmo=0${cursor}`,accountId?{headers:{"X-OpenAI-Expected-Account-Id":accountId}}:{});
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    const rawItems = Array.isArray(res.json.items) ? res.json.items : [];
    if (accountId && (!Array.isArray(res.json.items) || rawItems.length>limit ||
        (res.json.cursor!=null&&(typeof res.json.cursor!=="string"||!res.json.cursor)))) {
      return {state:"error",error:"project_page_unavailable"};
    }
    const projects = rawItems.slice(0, limit).map((item) => {
      const g = (item.gizmo && item.gizmo.gizmo) || item.gizmo || item;
      return {
        id: g.id || null,
        name: (g.display && g.display.name) || g.name || "",
        updated_at: g.updated_at || null,
      };
    });
    return { state: "ok", projects, next_cursor: res.json.cursor || null };
  }

  async function readProject(opts = {},accountId=null) {
    if (opts.expected_account_id!=null||opts.expected_user_id!=null) {
      if (accountId!=null) return {state:"error",error:"pinned_read_identity_unconfirmed"};
      const clean={...opts,expected_account_id:null,expected_user_id:null};
      return withPinnedIdentity(opts,account=>readProject(clean,account));
    }
    const fetchOpts=accountId?{headers:{"X-OpenAI-Expected-Account-Id":accountId}}:{};
    const { project_id } = opts;
    if (!project_id) {
      return { state: "error", error: "project_id_required", detail: "project_id is required" };
    }
    if (opts.metadata_only) {
      const res = await apiFetch(`/gizmos/${encodeURIComponent(project_id)}`,fetchOpts);
      if (!res.ok || !res.json) return backendFailure(res);
      const gizmo = res.json.gizmo?.gizmo || res.json.gizmo;
      const name = gizmo?.display?.name || gizmo?.name;
      if (gizmo?.id !== project_id || typeof name !== "string" || !name) {
        return { state: "error", error: "project_identity_unavailable" };
      }
      return { state: "ok", project_id, name };
    }
    const cursor = opts.cursor ? `&cursor=${encodeURIComponent(opts.cursor)}` : "";
    const res = await apiFetch(
      `/gizmos/${encodeURIComponent(project_id)}/conversations?limit=${Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT))}${cursor}`,
      fetchOpts
    );
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    const items = Array.isArray(res.json.items) ? res.json.items : [];
    return {
      state: "ok",
      project_id,
      chats: items.map((c) => ({
        id: c.id,
        title: c.title || "",
        update_time: c.update_time || null,
        update_time_unix: updatedUnix(c.update_time),
      })),
      next_cursor: res.json.cursor || null,
    };
  }

  async function createProject(opts = {}) {
    const name = typeof opts.name === "string" ? opts.name.trim() : "";
    if (!name) {
      return { state: "error", error: "project_name_required", detail: "non-empty name required" };
    }
    // Only the Rust original-operation owner invokes this mutation. Verify
    // the pinned pair before POST and return its assigned ID immediately;
    // Rust persists that identity before separately requesting readback.
    const expectedAccount=modelToken(opts.expected_account_id),expectedUser=modelToken(opts.expected_user_id);
    if (!expectedAccount||!expectedUser) return {state:"error",error:"project_owner_unavailable",pre_dispatch:true};
    const me=await apiFetch("/me");
    if (!me.ok||!me.json) return {...backendFailure(me),pre_dispatch:true};
    const identity=await accountFromMe(me.json);
    setObservedAccount(identity.accountId,identity.userId);
    if (identity.accountId!==expectedAccount||identity.userId!==expectedUser) {
      return {state:"error",error:"project_owner_mismatch",pre_dispatch:true};
    }
    const payload = {
      name,
      instructions: typeof opts.instructions === "string" ? opts.instructions : "",
      ...(typeof opts.memory_scope === "string" && opts.memory_scope.trim()
        ? { memory_scope: opts.memory_scope.trim() }
        : {}),
    };
    const res = await apiFetch("/projects", {
      method: "POST",
      headers: {"X-OpenAI-Expected-Account-Id":expectedAccount},
      body: JSON.stringify(payload),
    });
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    if (res.json.error) {
      return {
        state: "error",
        error: "project_create_failed",
        detail: truncate(String(res.json.error), 512),
      };
    }
    const g =
      (res.json.resource && res.json.resource.gizmo) ||
      res.json.gizmo ||
      res.json.resource ||
      res.json;
    return {
      state: "assigned",
      account_id:expectedAccount,user_id:expectedUser,
      project_id: g.id || null,
      name: (g.display && g.display.name) || g.name || name,
      memory_scope: g.memory_scope || null,
    };
  }

  async function reconcilePendingNative(pending,lane,chat,matchedTurn) {
    const target=pending?.chat_id||matchedTurn?.chatId||chat;
    const reject=(error="native_reconciliation_required")=>({state:"error",error,
      generating:false,lane_id:lane,chat_id:target||chat||null});
    if (!pending || pending.lane_id!==lane || pending.temporary || !pending.prepared ||
        typeof pending.nonce!=="string" || !modelToken(target) ||
        (chat&&target!==chat) || (matchedTurn?.chatId&&matchedTurn.chatId!==target)) return reject();
    const prepared=pending.prepared;
    const me=await apiFetch("/me");
    if (!me.ok||!me.json) return {...reject(me.error||"durable_lane_account_unconfirmed"),
      ...(me.retry_after?{retry_after:me.retry_after}:{})};
    const identity=await accountFromMe(me.json);
    setObservedAccount(identity.accountId,identity.userId);
    if (!identity.accountId || prepared.selection?.account_id!==identity.accountId ||
        (prepared.selection.user_id??null)!==(identity.userId??null)) return reject("durable_lane_account_unconfirmed");
    const epoch=accountIdentityEpoch;
    const observed=await observeRemoteChat(target,null,{accountId:identity.accountId,prepared});
    if (["backend_http_429","local_rate_limit","retry_after_cooldown"].includes(observed.error))
      return {...reject(observed.error),...(observed.retry_after?{retry_after:observed.retry_after}:{})};
    if (accountIdentityEpoch!==epoch || cachedAccountId!==identity.accountId ||
        cachedUserId!==identity.userId || observed.ready_for_send!==true ||
        observed.project_id!==prepared.selection.project_id || !observed.native_branch ||
        !modelToken(observed.current_node)) return reject();
    const branch=observed.native_branch;
    let state;
    if (observed.remote_stream_status==="COMPLETE" && branch.successful) state="settled";
    else if (observed.remote_stream_status==="FAILURE") state="error";
    else if (observed.remote_stream_status==="COMPLETE" && pending.stop_confirmed===true) state="stopped";
    else return reject();
    const receipt=nativeSettlement(lane,target,observed.current_node,prepared.selection,state,branch.message_id);
    if (!receipt) return reject();
    return {...receipt,native_settlement:receipt,native_receipt_nonce:pending.nonce,native_recovered:true,
      ...(state==="settled"?{assistant_text:branch.assistant_text,
        ...(branch.output_unavailable?{output_unavailable:true,output_error:"native_public_output_unavailable"}:{})}:{})};
  }

  function hasPublicNonAnswer(turn) {
    // A public recap/progress-only completion is not a missing known answer.
    // It retains its live items; historical answer recovery still needs an ID.
    return !turn.messageId && !turn.settlement?.message_id && [...turn.items.values()].some((item) =>
      item.committed && ["reasoning_summary", "commentary"].includes(item.kind) &&
      typeof item.text === "string" && item.text.trim());
  }

  function settledPublicOutput(turn) {
    const text = turn.assistantText;
    if (!turn.publicOutputUnavailable &&
        ((typeof text === "string" && text.trim()) || hasPublicNonAnswer(turn))) {
      return {assistant_text:typeof text === "string" ? text : "",output_unavailable:false};
    }
    return {assistant_text:"",output_unavailable:true,
      output_error:turn.publicOutputError || (turn.publicOutputUnavailable
        ? "native_public_visibility_conflict" : "native_public_output_unavailable"),
      ...(turn.publicOutputRetryAfter ? {output_retry_after:turn.publicOutputRetryAfter} : {})};
  }

  async function observeHistoricalNative(durable,matchedTurn,lane,chat,localOnly) {
    const reject=()=>({state:"error",error:"durable_lane_identity_unconfirmed",
      generating:false,lane_id:lane,chat_id:chat});
    if (durable.conflicted===true || durable.lane_id!==lane || !modelToken(durable.chat_id) ||
        (chat && chat!==durable.chat_id) || !modelToken(durable.remote_head) ||
        !((durable.state==="settled"&&durable.selection_settled===true) ||
          (durable.terminal_turn===true && durable.selection_settled===false &&
           (durable.state==="stopped" || (durable.state==="error"&&durable.error==="remote_stream_failed"))))) return reject();
    const historical={...durable,historical_disposition:true};
    if (durable.state!=="settled") return historical;
    historical.output_unavailable=true;
    const saved=matchedTurn?.settlement;
    const sameSelection=saved && ["account_id","user_id","project_id","catalog_scope","model","thinking_effort","scope","picker_verified"]
      .every(k=>(saved.selection?.[k]??null)===(durable.selection?.[k]??null));
    if (durable.message_id && matchedTurn && !matchedTurn.generating && !matchedTurn.publicOutputUnavailable &&
        typeof matchedTurn.assistantText === "string" && matchedTurn.assistantText.trim() && sameSelection &&
        saved.lane_id===lane && saved.chat_id===durable.chat_id &&
        saved.remote_head===durable.remote_head && saved.message_id===durable.message_id &&
        matchedTurn.messageId===durable.message_id && matchedTurn.lastNodeId===durable.remote_head) {
      return {...historical,...settledPublicOutput(matchedTurn)};
    }
    if (localOnly || !modelToken(durable.message_id)) return historical;
    const unavailable=(error,retry)=>({...historical,output_error:error,
      ...(retry?{output_retry_after:String(retry)}:{})});
    const me=await apiFetch("/me");
    if (!me.ok||!me.json) return unavailable(me.error||"durable_lane_account_unconfirmed",me.retry_after);
    const identity=await accountFromMe(me.json);
    setObservedAccount(identity.accountId,identity.userId);
    if (!identity.accountId || durable.selection?.account_id!==identity.accountId ||
        (durable.selection.user_id??null)!==(identity.userId??null)) {
      return unavailable("durable_lane_account_unconfirmed");
    }
    const epoch=accountIdentityEpoch;
    // Only the recorded final message under its recorded head is eligible.
    // No stream-status or current-head check: later turns are unrelated.
    const read=await apiFetch(`/conversation/${encodeURIComponent(durable.chat_id)}`,
      {headers:{"X-OpenAI-Expected-Account-Id":identity.accountId}});
    if (!read.ok||!read.json) return unavailable(read.error||"durable_lane_output_unavailable",read.retry_after);
    const conv=read.json;
    if (accountIdentityEpoch!==epoch || cachedAccountId!==identity.accountId ||
        cachedUserId!==identity.userId || !Object.hasOwn(conv,"gizmo_id") ||
        conv.gizmo_id!==durable.selection.project_id ||
        (conv.conversation_id!=null && conv.conversation_id!==durable.chat_id) ||
        !conv.mapping || !Object.hasOwn(conv.mapping,durable.remote_head)) {
      return unavailable("durable_lane_output_scope_unconfirmed");
    }
    const answer=originalPublicAnswer(conv,durable.remote_head,durable.message_id);
    if (!answer) return unavailable("durable_lane_output_unavailable");
    // Recovery is the same public output authority as live completion, not a
    // display-history excerpt. Preserve exact bytes and the live item bound.
    const text=answer.assistant_text;
    if (typeof text!=="string" || !text.trim()) return unavailable("durable_lane_output_unavailable");
    if (text.length>MAX_TEXT_CHARS) return unavailable("native_content_bound");
    return {...historical,output_unavailable:false,assistant_text:text};
  }

  function samePreparation(a,b) {
    return !!a && !!b && a.parent_id===b.parent_id &&
      Array.isArray(a.inputs) && Array.isArray(b.inputs) && a.inputs.length===b.inputs.length &&
      a.inputs.every((item,i)=>item.id===b.inputs[i]?.id && item.role===b.inputs[i]?.role) &&
      ["scope","picker_verified","account_id","user_id","project_id","catalog_scope","model","thinking_effort"]
        .every(k=>k==="user_id" ? (a.selection?.[k]??null)===(b.selection?.[k]??null) : a.selection?.[k]===b.selection?.[k]);
  }
  function temporaryCompletion(turn) {
    if (!turn?.temporary || !turn.dispatched || !turn.completed || turn.generating ||
        turn.error || turn.stopped || !turn.receiptNonce || !turn.prepared) return null;
    return {temporary:true,dispatched:true,completed:true,generating:false,stopped:false,failed:false,
      lane_id:turn.laneId,nonce:turn.receiptNonce,chat_id:turn.chatId||null,prepared:turn.prepared};
  }
  function matchesRetainedAttempt(pending,turn,lane,chat) {
    return !!turn && pending.lane_id===lane && turn.laneId===lane &&
      pending.nonce===turn.receiptNonce && pending.temporary===turn.temporary &&
      (!pending.chat_id || pending.chat_id===turn.chatId) &&
      (!chat || chat===turn.chatId) &&
      (!pending.expected_account_id || pending.expected_account_id===turn.selection.account_id) &&
      (!pending.expected_user_id || pending.expected_user_id===turn.selection.user_id) &&
      (!pending.strict_project || pending.expected_project_id===turn.selection.project_id) &&
      (!pending.prepared || samePreparation(pending.prepared,turn.prepared));
  }

  async function observeChat(opts = {}) {
    const requestedLaneId =
      typeof opts.lane_id === "string" && opts.lane_id.trim() ? opts.lane_id.trim() : null;
    const requestedChatId =
      typeof opts.chat_id === "string" && opts.chat_id.trim() ? opts.chat_id.trim() : null;
    const turn = findTrackedTurn({
      laneId: requestedLaneId,
      chatId: requestedChatId,
      preferGenerating: true,
    });
    const matchedTurn =
      turn &&
      (!requestedLaneId || turn.laneId === requestedLaneId) &&
      (!requestedChatId || turn.chatId === requestedChatId)
        ? turn
        : null;

    if (opts.durable_lane && opts.pending_native && !matchedTurn?.generating &&
        matchesRetainedAttempt(opts.pending_native,matchedTurn,requestedLaneId,requestedChatId)) {
      const pending=opts.pending_native;
      const retained=matchedTurn.retainedRejection;
      if (retained && !matchedTurn.dispatched) {
        return {...retained,native_retained_rejection:retained,native_receipt_nonce:pending.nonce,
          native_disposition_durable:false,recovery_required:true};
      }
      const receipt=matchedTurn.settlement,durable=opts.durable_lane;
      if (receipt && pending.prepared &&
          (receipt.remote_head!==durable.remote_head || receipt.message_id!==durable.message_id ||
           receipt.state!==durable.state || !samePreparation(matchedTurn.prepared,
             {...pending.prepared,selection:durable.selection}))) {
        return {...receipt,native_settlement:receipt,native_receipt_nonce:pending.nonce,
          native_recovered:!opts.local_only,native_disposition_durable:false,recovery_required:true};
      }
    }
    if (opts.durable_lane) {
      return observeHistoricalNative(opts.durable_lane,matchedTurn,requestedLaneId,requestedChatId,opts.local_only===true);
    }
    if (requestedLaneId && opts.pending_native && !matchedTurn?.generating) {
      const pending=opts.pending_native;
      const exact=matchesRetainedAttempt(pending,matchedTurn,requestedLaneId,requestedChatId);
      const temporary=exact && !pending.stop_confirmed && pending.prepared
        ? temporaryCompletion(matchedTurn) : null;
      const rejected=exact && !matchedTurn.dispatched ? matchedTurn.retainedRejection : null;
      if (temporary || rejected) {
        const retained={lane_id:requestedLaneId,chat_id:matchedTurn.chatId||null,generating:false,
          native_disposition_durable:false,selection_durable:false,recovery_required:true,
          ...(temporary ? {native_temporary_completion:temporary} :
            {native_retained_rejection:rejected,native_receipt_nonce:pending.nonce})};
        if (opts.local_only) return {...retained,state:"error",error:"native_reconciliation_required",
          native_completion_retained:!!temporary};
        return {...retained,...(temporary ? {state:"settled",temporary:true,output_unavailable:true} : rejected)};
      }
      if (exact && pending.prepared && matchedTurn.settlement) {
        return {...matchedTurn.settlement,native_settlement:matchedTurn.settlement,
          native_receipt_nonce:pending.nonce,native_recovered:!opts.local_only,
          native_disposition_durable:false,...settledPublicOutput(matchedTurn)};
      }
      const target=pending?.chat_id||matchedTurn?.chatId||requestedChatId;
      if (opts.local_only || opts.retained_only) {
        return {state:"error",error:"native_reconciliation_required",generating:false,
          lane_id:requestedLaneId,chat_id:target||null,
          selection:pending?.prepared?.selection??null,
          remote_recovery_required:pending?.lane_id===requestedLaneId && !!pending.prepared &&
            !pending.temporary && Boolean(modelToken(target)) && (!requestedChatId||requestedChatId===target)};
      }
      return reconcilePendingNative(pending,requestedLaneId,requestedChatId,matchedTurn);
    }
    if ((opts.local_only || requestedLaneId) && !matchedTurn) {
      // A positive local absence is not a terminal disposition.
      if (requestedLaneId && !activeTurns.has(requestedLaneId)) {
        return {state:"not_found",generating:false,local_identity_missing:true,
          lane_id:requestedLaneId,chat_id:requestedChatId};
      }
      return {state:"not_found",generating:false};
    }
    if (matchedTurn && matchedTurn.generating) {
      return {
        state: "in_progress",
        lane_id: matchedTurn.laneId,
        chat_id: matchedTurn.chatId || requestedChatId,
        generating: true,
        message_id: matchedTurn.messageId,
        assistant_text: matchedTurn.assistantText,
        ...(matchedTurn.publicOutputUnavailable ? {output_unavailable:true,output_error:"native_public_visibility_conflict"} : {}),
        ...(matchedTurn.dispatched ? { selection: matchedTurn.selection } : {}),
      };
    }

    if (matchedTurn && (opts.local_only || requestedLaneId || !requestedChatId) && matchedTurn.error) {
      return {
        state: "error",
        terminal_turn: true,
        lane_id: matchedTurn.laneId,
        error: matchedTurn.error.code,
        detail: matchedTurn.error.detail,
        ...(matchedTurn.error.retry_after ? { retry_after: matchedTurn.error.retry_after } : {}),
        chat_id: matchedTurn.chatId || requestedChatId,
        generating: false,
        ...(matchedTurn.dispatched ? { selection: matchedTurn.selection } : {}),
      };
    }

    if (opts.local_only || requestedLaneId) {
      return { state: matchedTurn.stopped ? "stopped" : "settled", lane_id: matchedTurn.laneId,
        chat_id: matchedTurn.chatId, generating: false, message_id: matchedTurn.messageId,
        ...settledPublicOutput(matchedTurn),
        ...(matchedTurn.dispatched ? { selection: matchedTurn.selection,
          remote_head: matchedTurn.lastNodeId || matchedTurn.messageId || null } : {}),
        ...(matchedTurn.settlement ? {native_settlement:matchedTurn.settlement,
          native_receipt_nonce:matchedTurn.receiptNonce,
          ...(!opts.local_only && opts.pending_native ? {native_recovered:true}: {})} : {}) };
    }

    const chatId = requestedChatId || (matchedTurn && matchedTurn.chatId) || currentChatIdFromUrl();
    if (!chatId) {
      return {
        state: "settled",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        chat_id: null,
        generating: false,
        message_id: (matchedTurn && matchedTurn.messageId) || null,
        assistant_text: (matchedTurn && matchedTurn.assistantText) || "",
      };
    }

    return observeRemoteChat(chatId, matchedTurn);
  }

  // Internal-only arguments permit the one locally reserved send to recheck
  // remote readiness without mistaking its reservation for an external turn.
  // No public observation option can exclude another active lane.
  async function observeRemoteChat(chatId, matchedTurn = null, reservation = null) {
    const accountId = reservation?.accountId || null;
    // Check server-side stream_status so remote mobile/web turns on this chat_id
    // are observed as in_progress before any automated wake-up or report injection.
    const ssRes = await apiFetch(
      `/conversation/${encodeURIComponent(chatId)}/stream_status`,
      { method: "GET", ...(accountId ? { headers: { "X-OpenAI-Expected-Account-Id": accountId } } : {}) },
      8000
    );
    if (ssRes.status === 429 || ssRes.error === "local_rate_limit") {
      return {
        state: "error",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        error: ssRes.error || "backend_http_429",
        detail: ssRes.text || "Too many requests",
        ...(ssRes.retry_after ? { retry_after: ssRes.retry_after } : {}),
        chat_id: chatId,
        generating: false,
      };
    }
    if (!ssRes.ok || !ssRes.json || typeof ssRes.json.status !== "string") {
      return { ...backendFailure(ssRes), error: ssRes.error || "stream_status_unconfirmed",
        chat_id: chatId, generating: false };
    }
    const remoteStreamStatus = ssRes.json.status;
    if (remoteStreamStatus === "IS_STREAMING") {
      return {
        state: "in_progress",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        chat_id: chatId,
        generating: true,
        remote_stream_status: remoteStreamStatus,
        message_id: (matchedTurn && matchedTurn.messageId) || null,
        assistant_text: (matchedTurn && matchedTurn.assistantText) || "",
      };
    }

    // AppHost polling recognizes COMPLETE and FAILURE as terminal stream
    // states, not an arbitrary non-IS_STREAMING string. A successful read
    // of earlier history cannot establish readiness for an unknown stream.
    if (!["COMPLETE", "FAILURE"].includes(remoteStreamStatus)) {
      return { state: "error", error: "stream_status_unconfirmed",
        chat_id: chatId, generating: false,
        remote_stream_status: truncate(remoteStreamStatus, 64) };
    }
    const rd = await readChat({ chat_id: chatId, limit: 10, require_observable: true,
      recover_prepared:reservation?.prepared||null }, accountId);
    if (rd.state !== "ok" || !Array.isArray(rd.messages)) {
      return {
        state: "error",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        error: rd.error || "conversation_read_unconfirmed",
        detail: rd.detail || "Conversation read was not confirmed",
        ...(rd.retry_after ? { retry_after: rd.retry_after } : {}),
        chat_id: chatId,
        generating: false,
      };
    }
    // Remote reads yield to other local sends. Do not use the pre-read
    // matchedTurn as proof that the destination is still idle.
    const localActive = generatingTurns().find((t) => t.chatId === chatId && t !== reservation?.turn);
    if (localActive || rd.remote_async_activity === "active") {
      return { state: "in_progress", chat_id: chatId, generating: true,
        remote_stream_status: remoteStreamStatus,
        ...(localActive ? { lane_id: localActive.laneId } : {}) };
    }
    if (rd.remote_async_activity !== "idle") {
      return { state: "error", error: "conversation_activity_unconfirmed",
        chat_id: chatId, generating: false, remote_stream_status: remoteStreamStatus };
    }
    if (remoteStreamStatus === "FAILURE") {
      // The chat is ready for a new send, but the failed remote stream
      // does not settle an attached participant with an earlier answer.
      return { state: "error", error: "remote_stream_failed", chat_id: chatId,
        generating: false, remote_stream_status: remoteStreamStatus, ready_for_send: true,
        current_node: rd.current_node, project_id: rd.gizmo_id,
        ...(reservation?.prepared?{native_branch:rd.native_branch}:{}) };
    }
    const lastA = [...rd.messages].reverse().find((m) => m.role === "assistant");
    return {
      state: "settled",
      ready_for_send: true,
      current_node: rd.current_node, project_id: rd.gizmo_id,
      ...(reservation?.prepared?{native_branch:rd.native_branch}:{}),
      ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
      chat_id: chatId,
      generating: false,
      ...(remoteStreamStatus ? { remote_stream_status: remoteStreamStatus } : {}),
      message_id: (lastA && lastA.id) || (matchedTurn && matchedTurn.messageId) || null,
      assistant_text: (lastA && lastA.text) || (matchedTurn && matchedTurn.assistantText) || "",
    };
  }

  function emitNativeObservation(turn,chat,stopConfirmed) {
    if (turn.dispatched && typeof turn.receiptNonce==="string" &&
        typeof globalThis.__termuxChatGptStream==="function") {
      try {
        globalThis.__termuxChatGptStream(JSON.stringify({kind:"native_observed",
          lane_id:turn.laneId,nonce:turn.receiptNonce,chat_id:chat||null,stop_confirmed:stopConfirmed}));
      } catch (_) { /* persistence remains unresolved, never repeat the effect */ }
    }
  }

  async function stopSingleTurn(turn, client) {
    turn.stopped = true;
    if (!turn.generating) return true;
    if (turn.dispatched) {
      // A stop requested while startCompletionStream is awaiting its handle
      // is not evidence of a terminal turn. Retry against that same handle.
      if (!client || !turn.requestId || !turn.chatId) return false;
      try {
        await client.stopCompletion(
          { conversation_id: turn.chatId },
          { conduitToken: turn.conduitToken || undefined }
        );
      } catch (_) {
        return !turn.generating;
      }
      turn.stopConfirmed=true;
      emitNativeObservation(turn,turn.chatId,true);
      try {
        client.cancelStream(turn.requestId);
      } catch (_) {}
    }
    turn.resolveDone();
    return true;
  }

  async function stopGeneration(opts = {}) {
    const requestedLaneId =
      typeof opts.lane_id === "string" && opts.lane_id.trim() ? opts.lane_id.trim() : null;
    const requestedChatId =
      typeof opts.chat_id === "string" && opts.chat_id.trim() ? opts.chat_id.trim() : null;
    const stopAll = opts.all === true;
    if (requestedLaneId && !requestedChatId && !activeTurns.has(requestedLaneId)) {
      cancelledLanes.set(requestedLaneId, Date.now() + 300000);
      while (cancelledLanes.size > MAX_TRACKED_TURNS * 2) {
        cancelledLanes.delete(cancelledLanes.keys().next().value);
      }
    }

    const client = await ensureCompletionClient();

    if (stopAll && !requestedLaneId && !requestedChatId) {
      const targets = generatingTurns();
      if (targets.length === 0) {
        return {
          state: "idle",
          stopped: false,
          stopped_count: 0,
          stopped_chat_ids: [],
          chat_id: (lastTurn && lastTurn.chatId) || currentChatIdFromUrl(),
        };
      }
      const stoppedChatIds = [];
      let stoppedCount = 0;
      for (const t of targets) {
        if (await stopSingleTurn(t, client)) {
          stoppedCount++;
          if (t.chatId) stoppedChatIds.push(t.chatId);
        }
      }
      return {
        state: stoppedCount === targets.length ? "stopped" : "in_progress",
        stopped: stoppedCount === targets.length,
        stopped_count: stoppedCount,
        stopped_chat_ids: stoppedChatIds,
        native_stop_observations:targets.filter(t=>t.stopConfirmed&&t.receiptNonce)
          .map(t=>({lane_id:t.laneId,nonce:t.receiptNonce,chat_id:t.chatId})),
        remaining_active_count: generatingTurns().length,
      };
    }

    const turn = findTrackedTurn({
      laneId: requestedLaneId,
      chatId: requestedChatId,
      preferGenerating: true,
    });
    if (
      !turn ||
      !turn.generating ||
      (requestedLaneId && turn.laneId !== requestedLaneId) ||
      (requestedChatId && turn.chatId !== requestedChatId)
    ) {
      return {
        state: "idle",
        stopped: false,
        chat_id: requestedChatId || (turn && turn.chatId) || currentChatIdFromUrl(),
        ...(requestedLaneId ? { lane_id: requestedLaneId } : {}),
        remaining_active_count: generatingTurns().length,
      };
    }

    const stopped = await stopSingleTurn(turn, client);
    return {
      state: stopped ? "stopped" : "in_progress",
      stopped,
      lane_id: turn.laneId,
      chat_id: turn.chatId,
      ...(turn.stopConfirmed&&turn.receiptNonce?{native_stop_observations:[
        {lane_id:turn.laneId,nonce:turn.receiptNonce,chat_id:turn.chatId}]}:{}),
      remaining_active_count: generatingTurns().length,
    };
  }

  // Thin Option B structured message builder: maps typed Codex inputs
  // (`user`, `developer`, 1-turn `developer`, and `tool` results) directly onto
  // AppHost's unified `CompletionClient.startCompletionStream` wire schema.
  function buildStructuredWireMessages(plan) {
    if (!plan || !Array.isArray(plan.messages) || !plan.messages.length || plan.messages.length > 64 || typeof plan.parent_message_id !== "string" || !plan.parent_message_id) {
      return null;
    }
    const used = new Set();
    const messages = [];
    for (const entry of plan.messages) {
      if (!entry || typeof entry.id !== "string" || !/^[A-Za-z0-9_-]{1,256}$/.test(entry.id) || used.has(entry.id) || !Array.isArray(entry.parts) || !entry.parts.length || entry.parts.some(p => typeof p !== "string")) {
        return null;
      }
      used.add(entry.id);
      if (entry.role === "user" || entry.role === "developer") {
        const meta = {};
        if (entry.role === "developer") {
          meta.is_visually_hidden_from_conversation = true;
          if (entry.one_turn === true) meta.exclude_after_next_user_message = true;
        } else if (entry.hidden === true) {
          meta.is_visually_hidden_from_conversation = true;
        }
        messages.push({
          id: entry.id,
          author: { role: entry.role },
          create_time: Date.now() / 1000,
          content: { content_type: "text", parts: entry.parts },
          ...(Object.keys(meta).length > 0 ? { metadata: meta } : {}),
        });
      } else {
        return null;
      }
    }
    return messages;
  }

  function selectionRejected(error, detail) {
    return { state: "error", error, detail, pre_dispatch: true };
  }

  // The existing original lane owns one bounded pre-effect storage
  // acknowledgement. No second send path or retry is created.
  const preparationAcks=new Map();
  function ackNativePreparation(ack) {
    const pending=preparationAcks.get(ack?.lane_id);
    if (!pending || pending.nonce!==ack?.nonce || typeof ack?.ok!=="boolean") return false;
    pending.resolve(ack.ok && activeTurns.get(ack.lane_id)?.ownerConflict!==true);
    return true;
  }
  // The private writer can invalidate an already-prepared active attempt.
  // This only fences the existing synchronous request guard; it neither
  // stops an accepted stream nor asserts that no effect has occurred.
  function fenceNativeAttempts(attempts) {
    if (!Array.isArray(attempts) || attempts.length>256) return false;
    for (const a of attempts) {
      const turn=activeTurns.get(a?.lane_id);
      if (turn && turn.receiptNonce===a.nonce) {
        turn.ownerConflict=true;
        const pending=preparationAcks.get(a.lane_id);
        if (pending?.nonce===a.nonce) pending.resolve(false);
      }
    }
    return true;
  }
  async function persistPreparation(lane,nonce,prepared) {
    if (typeof nonce!=="string" || typeof globalThis.__termuxChatGptStream!=="function" ||
        preparationAcks.has(lane)) return false;
    let timer;
    const ack=new Promise(resolve=>{
      preparationAcks.set(lane,{nonce,resolve});
      timer=setTimeout(()=>resolve(false),15000);
    });
    try {
      globalThis.__termuxChatGptStream(JSON.stringify({kind:"native_prepared",lane_id:lane,nonce,prepared}));
      return await ack;
    } catch (_) {
      return false;
    } finally {
      clearTimeout(timer);
      if (preparationAcks.get(lane)?.nonce===nonce) preparationAcks.delete(lane);
    }
  }

  async function sendMessage(opts = {}) {
    const candidate = opts.native_candidate || null;
    if (isLoginRequired()) {
      return selectionRejected("login_required", "ChatGPT account login required");
    }
    const prompt = typeof opts.prompt === "string" ? opts.prompt : "";
    if (!candidate && !prompt.trim()) {
      return selectionRejected("prompt_required", "non-empty prompt required");
    }

    let chatId = typeof opts.chat_id === "string" && opts.chat_id.trim() ? opts.chat_id.trim() : null;
    const laneId =
      typeof opts.lane_id === "string" && opts.lane_id.trim() ? opts.lane_id.trim() : newUuid();

    const blockedLane = () => {
      const cancelledUntil = cancelledLanes.get(laneId);
      if (cancelledUntil > Date.now()) return { state: "stopped", lane_id: laneId, pre_dispatch:true };
      const liveTurns = generatingTurns();
      if (activeTurns.has(laneId) && (activeTurns.get(laneId).generating || activeTurns.get(laneId).dispatched)) {
        return {
          state: "error",
          error: "generation_already_active",
          pre_dispatch: false,
          detail: "original lane has an active or attempted response; reconcile instead of replay",
          lane_id: laneId,
          chat_id: activeTurns.get(laneId).chatId || chatId,
        };
      }
      if (chatId) {
        const sameChat = liveTurns.find((t) => t.chatId === chatId);
        if (sameChat) {
          return {
            state: "error",
            error: "generation_already_active",
            pre_dispatch: true,
            detail: "conversation already has an active response (cannot send to the currently generating chat; omit chat_id for a new chat or target a different chat_id)",
            lane_id: sameChat.laneId,
            chat_id: chatId,
          };
        }
      }
      if (liveTurns.length >= MAX_CONCURRENT_GENERATING) {
        return {
          state: "error",
          error: "too_many_active_generations",
          pre_dispatch: true,
          detail: `at most ${MAX_CONCURRENT_GENERATING} concurrent lanes are allowed`,
          active_turn_count: liveTurns.length,
        };
      }

      return null;
    };
    const initialBlock = blockedLane();
    if (initialBlock) return initialBlock;
    if (Date.now() < retryAfterUntil) {
      return {
        state: "error",
        error: "backend_http_429",
        pre_dispatch: true,
        detail: "Retry-After cooldown",
        retry_after: String(remainingRetryAfterSecs()),
      };
    }

    const shouldWaitForBoot =
      isElectronAppOrigin() || Boolean(location && location.protocol === "about:");
    const client = await ensureCompletionClient(shouldWaitForBoot ? 30000 : 0);
    if (!client) {
      return {
        state: "error",
        error: "completion_client_unavailable",
        pre_dispatch: true,
        detail: "in-app CompletionClient not initialized yet",
      };
    }

    const expectedAccountId = opts.expected_account_id == null ? null : modelToken(opts.expected_account_id);
    const expectedUserId = opts.expected_user_id == null ? null : modelToken(opts.expected_user_id);
    if (opts.expected_user_id != null && (!expectedUserId || !expectedAccountId || opts.strict_project!==true)) {
      return selectionRejected("pinned_user_unavailable", "Invalid pinned user authority");
    }
    if (opts.expected_account_id != null && !expectedAccountId) {
      return selectionRejected("pinned_account_unavailable", "Invalid pinned account");
    }
    const accountCacheFresh =
      Boolean(cachedAccountId) && Date.now() - cachedAccountVerifiedAt < ACCOUNT_CACHE_TTL_MS;
    const mustRefreshAccount = !accountCacheFresh ||
      (expectedAccountId && cachedAccountId !== expectedAccountId && cachedUserId !== expectedAccountId) ||
      (expectedUserId && cachedUserId!==expectedUserId) ||
      (!candidate && (opts.verify_identity === true || Boolean(expectedAccountId)));
    if (mustRefreshAccount) {
      let me = await apiFetch("/me");
      for (let attempt = 0; attempt < 4 && !me.ok && me.status === 0 && isElectronAppOrigin(); attempt++) {
        await new Promise((r) => setTimeout(r, 1500));
        me = await apiFetch("/me");
      }
      if (!me.ok || !me.json) {
        setObservedAccount(null, null);
        if ([401, 403, 432].includes(me.status)) return selectionRejected("login_required", "ChatGPT account login required");
        return { ...backendFailure(me), pre_dispatch: true };
      }
      const identity = await accountFromMe(me.json);
      setObservedAccount(identity.accountId, identity.userId);
    }
    const dispatchAccountId = cachedAccountId;
    const dispatchUserId = cachedUserId;
    if (!dispatchAccountId) return selectionRejected("pinned_account_unavailable", "Verified native ChatGPT account unavailable");
    if (expectedAccountId && expectedAccountId !== dispatchAccountId && expectedAccountId !== cachedUserId) {
      return selectionRejected("pinned_account_mismatch", "Active ChatGPT account does not match pinned session");
    }
    if (expectedUserId && (dispatchUserId!==expectedUserId || dispatchAccountId!==expectedAccountId)) {
      return selectionRejected("pinned_user_mismatch", "Active ChatGPT user does not match the original authority");
    }
    // Legacy user-id pins can be reconciled only to an exact native account,
    // and are preserved as the existing outer session identity.
    const observedIdentity = expectedAccountId || dispatchAccountId;
    if (opts.strict_project === true && (expectedAccountId!==dispatchAccountId || !modelToken(opts.lane_id))) {
      return selectionRejected("pinned_account_unavailable", "Pinned dispatch requires account and lane");
    }

    let projectId =
      typeof opts.project_id === "string" && opts.project_id.trim() ? opts.project_id.trim() : null;
    let parentMessageId = candidate ? candidate.parent_message_id : newUuid();
    let missedRemoteSyncText = "";
    let syncedRemoteNode = null;
    let remoteSnapshot = null;

    // Resolve the live server `current_node` on continuations so turns sent from
    // ChatGPT Web/Mobile App between Codex TUI turns are never forked/orphaned,
    // and surface any missed remote turns as a concise opening commentary block.
    if (chatId) {
      const convRes = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`,
        { headers: { "X-OpenAI-Expected-Account-Id": dispatchAccountId } });
      if (!convRes.ok || !convRes.json) return { ...backendFailure(convRes), pre_dispatch: true };
      remoteSnapshot = convRes.json;
      const remoteNode = modelToken(remoteSnapshot.current_node);
      if (!remoteNode || !extractLinearMessages(remoteSnapshot, true)) {
        return selectionRejected("conversation_read_unconfirmed", "Target conversation snapshot unavailable");
      }
      if ((opts.strict_project || opts.is_continuation || projectId) &&
          (remoteSnapshot.gizmo_id || null) !== projectId) {
        return selectionRejected("pinned_project_mismatch", "Target conversation belongs to a different project");
      }
      if (!projectId && typeof remoteSnapshot.gizmo_id === "string") projectId = remoteSnapshot.gizmo_id;
      if (candidate && remoteNode !== parentMessageId) {
        if (opts.frozen_original_parent === true) {
          return selectionRejected("original_head_changed", "Frozen original parent no longer matches the native head");
        }
        const missed = extractMissedRemoteTurns(remoteSnapshot, parentMessageId);
        if (missed.length > 0) {
          missedRemoteSyncText = formatMissedRemoteTurnsCommentary(missed);
          syncedRemoteNode = remoteNode;
        }
      }
      parentMessageId = remoteNode;
    }

    const isTemporary = opts.temporary === true;
    const catalogScope = !isTemporary && projectId ? "gizmo" : "chat";
    const discovered = await discoverModelAuthority(dispatchAccountId, catalogScope);
    if (discovered.state !== "ok") return { ...discovered, pre_dispatch: true };
    const continuing = Boolean(chatId || opts.selection_continuation);
    let binding = null;
    let sourceHead=parentMessageId;
    let sourceChat=chatId;
    // A compaction handoff is a continuation of the existing native owner,
    // not a new default. Confirm the source's actual current head.
    if (!sourceChat && opts.selection_continuation && modelToken(opts.selection_source_chat)) {
      sourceChat=opts.selection_source_chat;
      const source=await observeRemoteChat(sourceChat,null,{accountId:dispatchAccountId});
      if (source.state!=="settled" || source.ready_for_send!==true ||
          source.project_id!==(projectId||null) || !modelToken(source.current_node)) {
        return selectionRejected("model_selection_unconfirmed","Handoff source selection is unconfirmed");
      }
      sourceHead=source.current_node;
    }
    const receipts=Array.isArray(opts.bound_selections)?opts.bound_selections:[];
    const matching=receipts.filter(receipt=>receipt?.selection_settled===true &&
      receipt.state==="settled" && receipt.chat_id===sourceChat &&
      receipt.remote_head===sourceHead && receipt.selection?.scope==="wire_only" &&
      receipt.selection.account_id===dispatchAccountId &&
      (receipt.selection.user_id??null)===(dispatchUserId??null) &&
      receipt.selection.project_id===(projectId||null));
    if (matching.length>1) return selectionRejected("model_selection_unconfirmed","Conflicting owner selection evidence");
    if (matching.length===1) binding=matching[0].selection;
    const selectionEpoch = accountIdentityEpoch;
    if (opts.preserve_selection === true && (!continuing || !binding)) {
      return selectionRejected("model_selection_unconfirmed", "Existing owner selection is not established");
    }
    const frozen=opts.frozen_retry_selection;
    if (frozen!=null && ((frozen.user_id??null)!==(dispatchUserId??null) ||
        frozen.project_id!==(projectId||null))) {
      return selectionRejected("model_selection_unconfirmed","Original prepared owner/project changed");
    }
    const resolved = resolveSelection(discovered.authority, opts, binding, continuing);
    if (resolved.state !== "ok") return resolved;
    if (opts.preserve_selection === true &&
        (resolved.selection.model !== binding.model || resolved.selection.thinking_effort !== binding.thinking_effort)) {
      return selectionRejected("model_selection_unconfirmed", "Continuation cannot override its owner selection");
    }
    const selection = { ...resolved.selection, user_id:dispatchUserId||null, project_id: projectId || null };
    const modelSlug = selection.model;
    const thinkingEffort = selection.thinking_effort;
    const selectionReceipt = { selection };

    const userMsgId = newUuid();
    const wireMessages = candidate ? buildStructuredWireMessages(candidate) : null;
    if (candidate && !wireMessages) {
      return {
        state: "error",
        error: "native_input_unsupported",
        pre_dispatch: true,
        detail: "invalid structured message payload",
      };
    }
    const requestPayload = {
      action: "next",
      ...(chatId ? { conversation_id: chatId } : {}),
      ...(!isTemporary && projectId ? { gizmo_id: projectId } : {}),
      conversation_mode: !isTemporary && projectId
        ? { kind: "gizmo_interaction", gizmo_id: projectId }
        : { kind: "primary_assistant" },
      ...(isTemporary ? { history_and_training_disabled: true, is_do_not_remember: true } : {}),
      supported_encodings: ["v1"],
      messages: candidate ? wireMessages : [
        {
          id: userMsgId,
          author: { role: "user" },
          create_time: Date.now() / 1000,
          content: { content_type: "text", parts: [prompt] },
        },
      ],
      model: modelSlug,
      parent_message_id: parentMessageId,
      ...(thinkingEffort ? { thinking_effort: thinkingEffort } : {}),
      timezone:
        (typeof Intl !== "undefined" &&
          Intl.DateTimeFormat &&
          Intl.DateTimeFormat().resolvedOptions().timeZone) ||
        "UTC",
      timezone_offset_min: new Date().getTimezoneOffset(),
    };

    let resolveDone;
    const donePromise = new Promise((resolve) => {
      resolveDone = resolve;
    });

    let done = false;
    const turn = {
      dispatched: false,
      completed: false,
      temporary:isTemporary,
      prepared:null,
      retainedRejection:null,
      settlement: null,
      receiptNonce:opts.owner_receipt_nonce||null,
      ownerConflict:false,
      laneId,
      startedAt: new Date().toISOString(),
      requestId: null,
      conduitToken: null,
      chatId,
      projectId,
      model: modelSlug,
      selection,
      generating: true,
      stopped: false,
      stopConfirmed:false,
      observedChatId:chatId,
      error: null,
      messageId: null,
      lastNodeId: null,
      assistantText: "",
      publicOutputUnavailable: false,
      items: new Map(),
      donePromise,
      resolveDone: () => {
        if (done) return;
        done = true;
        turn.generating = false;
        if (turn.completed && turn.dispatched && !turn.error && !turn.stopped && !isTemporary &&
            modelToken(turn.chatId) && modelToken(turn.lastNodeId)) {
          turn.settlement=nativeSettlement(laneId,turn.chatId,turn.lastNodeId,selection,
            "settled",turn.messageId||null);
        }
        if (!turn.dispatched && (turn.error || turn.stopped)) {
          turn.retainedRejection=turn.error ? {
            state:"error",error:turn.error.code,retry_after:turn.error.retry_after,
            pre_dispatch:true,lane_id:laneId,chat_id:turn.chatId
          } : {state:"stopped",pre_dispatch:true,lane_id:laneId,chat_id:turn.chatId};
        }
        // One native completion event is independent of the output stream
        // subscription and bounded HTTP wait; Rust owns persistence/wake.
        if (typeof opts.owner_receipt_nonce==="string" && typeof globalThis.__termuxChatGptStream==="function") {
          try {
            globalThis.__termuxChatGptStream(JSON.stringify({kind:"native_finished",lane_id:laneId,
              nonce:opts.owner_receipt_nonce,dispatched:turn.dispatched,completed:turn.completed,
              receipt:turn.settlement,temporary_completion:temporaryCompletion(turn),
              rejection:turn.retainedRejection}));
          } catch (_) { /* the durable admission remains the recovery fence */ }
        }
        resolveDone();
      },
    };
    // Auth, boot, and conversation reads above yield to other callers.
    const finalBlock = blockedLane();
    if (finalBlock) return finalBlock;
    activeTurns.set(laneId, turn);
    lastTurn = turn;
    pruneSettledTurns();

    const emitStream = opts.push_events === true && typeof globalThis.__termuxChatGptStream === "function"
      ? (payload) => globalThis.__termuxChatGptStream(JSON.stringify({ lane_id: laneId, ...payload }))
      : () => {};

    let lastActivity = 0;
    const activity = () => {
      const now = Date.now();
      if (now - lastActivity >= 1000) {
        lastActivity = now;
        emitStream({ kind: "activity" });
      }
    };

    const committedReasoningTexts = new Set();
    const committedReasoningHeadings = new Set();
    const extractReasoningHeading = (text) => {
      if (typeof text !== "string") return "";
      const firstLine = text.split("\n", 1)[0].trim();
      const bold = firstLine.match(/^\*\*(.+?)\*\*$/);
      return (bold ? bold[1] : firstLine).trim();
    };
    const noteCommittedReasoning = (text, headingHint = null) => {
      const norm = typeof text === "string" ? text.trim() : "";
      if (norm) {
        committedReasoningTexts.add(norm);
        const h = extractReasoningHeading(norm);
        if (h) committedReasoningHeadings.add(h);
      }
      if (typeof headingHint === "string" && headingHint.trim()) {
        committedReasoningHeadings.add(headingHint.trim());
      }
    };
    const isDuplicateReasoning = (text, headingHint = null) => {
      const norm = typeof text === "string" ? text.trim() : "";
      if (!norm) return true;
      if (committedReasoningTexts.has(norm)) return true;
      if (!norm.includes("\n") && committedReasoningHeadings.has(extractReasoningHeading(norm))) {
        return true;
      }
      if (headingHint && !norm.includes("\n") && committedReasoningHeadings.has(headingHint.trim())) {
        return true;
      }
      return false;
    };

    const committedMsgText = new Map();
    const activeExtItemId = new Map();
    const activeExtFullText = new Map();
    const committedCommentaryTexts = new Set();
    let lastCommittedCommentary = "";
    let suffixSeq = 0;

    const noteCommittedCommentary = (text) => {
      const norm = typeof text === "string" ? text.trim() : "";
      if (norm) {
        committedCommentaryTexts.add(norm);
        lastCommittedCommentary = norm;
      }
    };

    const publishText = (item) => emitStream({
      kind: "item_upsert", item_id: item.id, item_kind: item.kind,
      text: item.text, committed: item.committed, streamable: Boolean(item.streamable),
    });
    const commitText = (item) => {
      item.committed = true;
      if (item.kind === "reasoning_summary") noteCommittedReasoning(item.text);
      else if (item.kind === "commentary") {
        if (item.msgKey) {
          if (activeExtItemId.get(item.msgKey) === item.id) {
            const full = activeExtFullText.get(item.msgKey);
            if (typeof full === "string" && full) {
              committedMsgText.set(item.msgKey, full);
            }
            activeExtItemId.delete(item.msgKey);
            activeExtFullText.delete(item.msgKey);
          } else if (!committedMsgText.has(item.msgKey)) {
            committedMsgText.set(item.msgKey, item.text);
          }
        }
        noteCommittedCommentary(item.text);
      }
      publishText(item);
    };
    const removeDraft = (item) => {
      if (!item || item.committed) return;
      if (item.streamable && item.kind !== "answer") {
        // Preserve the existing reasoning-summary contract.
        console.warn("provider: append-only item revised or removed");
        commitText(item);
      } else {
        turn.items.delete(item.id);
        emitStream({ kind: "item_remove", item_id: item.id });
      }
    };
    const commitPriorItemsForNewMessage = (currentMsgKey, promoteInterimAnswer = false) => {
      let changedAnswer = false;
      for (const item of turn.items.values()) {
        if (item.committed || item.msgKey === currentMsgKey || item.kind === "tool_call") continue;
        if (item.kind === "answer") {
          if (!promoteInterimAnswer || item.streamable) continue;
          // A draft may be a pre-tool report, despite channel=final. Once
          // promoted to append-only, its published phase cannot change.
          turn.items.delete(item.id);
          emitStream({kind:"item_remove",item_id:item.id});
          if (turn.messageId === item.msgKey) turn.messageId = null;
          item.kind = "commentary";
          item.id = `commentary:${item.msgKey}`;
          changedAnswer = true;
          if (turn.items.has(item.id)) continue;
          turn.items.set(item.id,item);
        }
        if (item.kind === "commentary" && committedCommentaryTexts.has(item.text.trim())) removeDraft(item);
        else commitText(item);
      }
      if (changedAnswer) syncDerivedAssistantText();
    };

    const upsertTextItem = (itemId, itemKind, rawText, committed, msgKey = null,
      promoteInterimAnswer = false, eligible = false) => {
      if (candidate && typeof rawText === "string" && rawText.length > MAX_TEXT_CHARS) {
        turn.error = { code: "native_content_bound", detail: "candidate output exceeds supported item length" };
        return;
      }
      const text = truncate(rawText);
      const existing = turn.items.get(itemId);
      if (existing?.committed) return;
      if (!text) { removeDraft(existing); return; }
      if (msgKey !== null) commitPriorItemsForNewMessage(msgKey, promoteInterimAnswer);
      if (itemKind === "reasoning_summary" && !existing && isDuplicateReasoning(text)) return;
      if (itemKind === "commentary" && committed && committedCommentaryTexts.has(text.trim())) {
        removeDraft(existing);
        return;
      }
      const extendsPrior = existing?.kind === itemKind && text.startsWith(existing.text);
      const revised = existing?.streamable && (!extendsPrior || (!eligible && !committed));
      if (revised && itemKind !== "answer") {
        removeDraft(existing);
        return;
      }
      // Retain the latest raw answer and its already-published phase. Rust
      // holds non-append revisions until settlement and checks the projection.
      // A native message can finish before the turn, then receive a fuller
      // snapshot. Answers stay one append-only stream until onComplete;
      // only the turn owner commits them. Commentary/summaries retain their
      // existing per-message completion contract.
      const finalCommit = committed && itemKind !== "answer";
      const streamable = Boolean(existing?.streamable || (!finalCommit && eligible &&
        (committed || (extendsPrior && text.length > existing.text.length))));
      if (existing && existing.kind === itemKind && existing.text === text && !committed && existing.streamable === streamable) return;
      const item = { id: itemId, kind: itemKind, text, committed: Boolean(finalCommit), msgKey, streamable };
      turn.items.set(itemId, item);
      if (finalCommit) commitText(item);
      else publishText(item);
    };

    const syncDerivedAssistantText = () => {
      const answers = [];
      for (const item of turn.items.values()) {
        if (item.kind === "answer" && item.text) answers.push(item.text);
      }
      turn.assistantText = truncate(answers.join("\n\n"));
    };

    const isMessageCommitted = (msg) => Boolean(
      (typeof msg.status === "string" && msg.status !== "in_progress") ||
      msg.end_turn === true
    );

    // Native updates can omit earlier visibility metadata. A previously
    // disqualified identity requires a new explicit visible declaration.
    const nonPublicMessageKeys = new Set();
    const recordMessage = (msg) => {
      if (!msg || typeof msg !== "object" || turn.stopped || done) return;
      if (msg.id && msg.author?.role === "assistant") {
        turn.lastNodeId = msg.id;
      }
      const content = msg.content;
      const msgKey = String(msg.id || turn.messageId || `anon_${turn.items.size}`);
      const msgCommitted = isMessageCommitted(msg);
      const projection = publicMessageKind(msg);
      const answer=completedPublicAnswer(msg);
      if (answer && !turn.publicOutputUnavailable && !turn.error) {
        turn.messageId = answer.message_id;
      }
      if (!projection || projection.kind === "user") {
        // A later hidden or internal snapshot must not be promoted by the
        // generic draft/settlement path. Published visibility contradictions
        // fail closed rather than commit or repeat the underlying effect.
        if (msg.id) {
          nonPublicMessageKeys.add(msgKey);
          for (const item of turn.items.values()) {
            if (item.msgKey !== msgKey) continue;
            if (item.committed || item.streamable) {
              turn.publicOutputUnavailable = true;
            } else {
              emitStream({kind:"item_remove",item_id:item.id});
            }
            turn.items.delete(item.id);
          }
          if (turn.publicOutputUnavailable) {
            turn.items.clear();
            turn.messageId = null;
          } else if (turn.messageId === msg.id) {
            turn.messageId = null;
          }
          syncDerivedAssistantText();
        }
        return;
      }
      if (turn.error || turn.publicOutputUnavailable) return;
      if (nonPublicMessageKeys.has(msgKey)) {
        if (msg.metadata?.is_user_visible !== true) return;
        nonPublicMessageKeys.delete(msgKey);
      }
      const kind = projection.kind;
      if (kind === "progress") {
        if (msg.author?.role === "assistant" || msgCommitted) {
          upsertTextItem(`mcp:${msgKey}`, "reasoning_summary", projection.text, msgCommitted, msgKey, false, true);
        }
        return;
      }

      if (kind === "thoughts") {
        let emittedThought = false;
        if (Array.isArray(content.thoughts)) {
          const len = content.thoughts.length;
          for (const item of turn.items.values()) {
            if (item.msgKey === msgKey && item.id.startsWith(`thought:${msgKey}:`) &&
                Number(item.id.split(":").pop()) > len) removeDraft(item);
          }
          for (let i = 0; i < len; i++) {
            const entry = content.thoughts[i];
            const summary = typeof entry?.summary === "string" ? entry.summary.trim() : "";
            if (!summary) { removeDraft(turn.items.get(`thought:${msgKey}:${i + 1}`)); continue; }
            emittedThought = true;
            const thoughtCommitted = Boolean(i + 1 < len || entry.finished === true || msgCommitted);
            upsertTextItem(`thought:${msgKey}:${i + 1}`, "reasoning_summary", summary, thoughtCommitted, msgKey, false, true);
          }
        } else if (msg.metadata?.is_user_visible === true && typeof content.summary === "string") {
          const summary = content.summary.trim();
          if (summary) {
            emittedThought = true;
            upsertTextItem(`thought:${msgKey}`, "reasoning_summary", summary, msgCommitted, msgKey, false, true);
          }
        }
        if (!emittedThought) {
          const titles = extractVisibleReasoningTitles(msg);
          for (let i = 0; i < titles.length; i++) {
            const titleCommitted = Boolean(i + 1 < titles.length || msgCommitted);
            upsertTextItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], titleCommitted, msgKey, false, true);
          }
        }
        return;
      }

      if (kind === "reasoning_recap") {
        const recap = typeof content.content === "string" ? content.content : extractRawPartsText(msg);
        if (typeof recap === "string" && recap.trim()) {
          upsertTextItem(`recap:${msgKey}`, "reasoning_summary", recap.trim(), msgCommitted, msgKey, false, true);
        }
        return;
      }

      // No raw analysis or thought bodies enter the public item pipeline.
      // Without a public channel or explicit visibility a mutable text
      // snapshot cannot authorize publication; wait for a qualified snapshot.
      if (!msgCommitted && msg.channel == null && msg.metadata?.is_user_visible !== true) return;
      if (projection.reasoning) {
        const titles = extractVisibleReasoningTitles(msg);
        for (let i = 0; i < titles.length; i++) {
          const titleCommitted = Boolean(i + 1 < titles.length || msgCommitted);
          upsertTextItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], titleCommitted, msgKey, false, true);
        }
      }
      const raw = extractRawPartsText(msg);
      if (raw === null) return;
      if (candidate && raw.length > MAX_TEXT_CHARS) {
        turn.error = { code: "native_content_bound", detail: "candidate answer exceeds supported item length" };
        return;
      }
      if (msg.id && kind === "answer") turn.messageId = msg.id;
      if (kind === "answer") {
        // One answer identity owns every complete snapshot. Earlier public
        // commentary is a separate phase, never a prefix to subtract here.
        upsertTextItem(`answer:${msgKey}`,kind,raw,msgCommitted,msgKey,true,
          msgCommitted || msg.channel === "final");
        syncDerivedAssistantText();
        return;
      }

      // Commentary already delivered before more work is append-only. Its
      // incremental extensions do not own or truncate a later final answer.
      removeDraft(turn.items.get(`answer:${msgKey}`));
      if (turn.messageId === msgKey) turn.messageId = null;
      syncDerivedAssistantText();
      const priorCommitted = committedMsgText.get(msgKey);
      if (priorCommitted !== undefined) {
        const trimmedRaw = truncate(raw);
        if (
          !trimmedRaw ||
          trimmedRaw === priorCommitted ||
          trimmedRaw.trim() === priorCommitted.trim() ||
          priorCommitted.startsWith(trimmedRaw)
        ) {
          return;
        }
        if (trimmedRaw.startsWith(priorCommitted)) {
          const suffix = trimmedRaw.slice(priorCommitted.length).replace(/^\r?\n+/, "");
          if (suffix.trim()) {
            let extId = activeExtItemId.get(msgKey);
            if (!extId) {
              suffixSeq += 1;
              extId = `commentary:${msgKey}:ext:${suffixSeq}`;
              activeExtItemId.set(msgKey, extId);
            }
            activeExtFullText.set(msgKey, trimmedRaw);
            upsertTextItem(
              extId,
              "commentary",
              suffix,
              msgCommitted,
              msgKey,
              true,
              false,
            );
            syncDerivedAssistantText();
          }
        }
        return;
      }

      upsertTextItem(`commentary:${msgKey}`, "commentary", raw, msgCommitted, msgKey, true, false);
      syncDerivedAssistantText();
    };

    let sawDecodedEvent = false;
    const handleStreamPayload = (cid, msg, isInput) => {
      if (done) return;
      if (typeof cid === "string" && cid) {
        if (turn.chatId && turn.chatId !== cid) {
          turn.error = { code: "native_chat_changed", detail: "stream changed its original conversation identity" };
          return;
        }
        turn.chatId = cid;
        if (turn.observedChatId!==cid) {
          turn.observedChatId=cid;
          emitNativeObservation(turn,cid,false);
        }
      }
      if (!isInput && msg) {
        recordMessage(msg);
      }
    };
    const observeUsage = (usage) => {
      if (!usage || !Number.isSafeInteger(usage.input_tokens) || usage.input_tokens < 0 ||
          !Number.isSafeInteger(usage.output_tokens) || usage.output_tokens < 0 ||
          !Number.isSafeInteger(usage.input_tokens + usage.output_tokens)) return;
      turn.usage = { input_tokens: usage.input_tokens, output_tokens: usage.output_tokens,
        total_tokens: usage.input_tokens + usage.output_tokens };
    };
    const observeCompletion = {
      onDecodedEvent: (ev) => {
        sawDecodedEvent = true;
        if (!ev || typeof ev !== "object") return;
        activity();
        observeUsage(ev.payload?.usage || ev.update?.usage);
        const cid = ev?.update?.conversationId || ev?.payload?.conversation_id;
        const msg = ev?.update?.type === "message" ? ev.update.message : ev?.payload?.message;
        handleStreamPayload(cid, msg, ev?.isInputMessage === true);
      },
      onUpdate: (update) => {
        if (sawDecodedEvent || !update || typeof update !== "object") return;
        activity();
        observeUsage(update.usage);
        if (update.type === "message" && update.message) {
          handleStreamPayload(update.conversationId, update.message, false);
        } else if (typeof update.conversationId === "string" && update.conversationId) {
          handleStreamPayload(update.conversationId, null, false);
        }
      },
    };

    const settleItems = () => {
      const pending = Array.from(turn.items.values());
      for (const item of pending) {
        if (!item.committed) {
          commitText(item);
        }
      }
      emitStream({
        kind: "turn_completed",
        chat_id: turn.chatId,
        message_id: turn.messageId,
      });
    };

    try {
      if (turn.stopped) return { state: "stopped", lane_id: laneId, pre_dispatch:true };
      if (Date.now() < retryAfterUntil) {
        const ra = String(remainingRetryAfterSecs());
        turn.error = {code:"backend_http_429",detail:"Retry-After cooldown",retry_after:ra};
        turn.resolveDone();
        return { state: "error", error: "backend_http_429", detail: "Retry-After cooldown", pre_dispatch: true,
          retry_after: ra };
      }
      if (missedRemoteSyncText && syncedRemoteNode) {
        upsertTextItem(
          `sync:${chatId}:${syncedRemoteNode}`,
          "commentary",
          missedRemoteSyncText,
          true,
          null,
          false,
          false,
        );
      }
      const limited = await sendBudget.acquire(() => turn.stopped);
      if (turn.stopped || (limited && limited.cancelled)) {
        turn.generating = false;
        turn.resolveDone();
        return { state: "stopped", lane_id: laneId, pre_dispatch:true };
      }
      if (limited) {
        turn.error = { code: limited.error, detail: limited.text, retry_after: limited.retry_after };
        turn.resolveDone();
        return { ...backendFailure(limited), pre_dispatch: true, lane_id: laneId, chat_id: chatId };
      }
      if (Date.now() < retryAfterUntil) {
        const ra = String(remainingRetryAfterSecs());
        turn.error = { code: "backend_http_429", detail: "Retry-After cooldown", retry_after: ra };
        turn.resolveDone();
        return { state: "error", error: "backend_http_429", detail: "Retry-After cooldown", retry_after: ra, pre_dispatch: true };
      }
      if (turn.stopped) {
        turn.generating = false;
        turn.resolveDone();
        return { state: "stopped", lane_id: laneId, pre_dispatch:true };
      }
      // The initial snapshot was used to resolve the parent/selection, not
      // to authorize a later effect. Re-read after send-budget pacing with the
      // same account fence and the exact local reservation still held.
      const rejectAdmission = (result) => {
        turn.error = { code: result.error, detail: result.detail, retry_after: result.retry_after };
        turn.resolveDone();
        return { ...result, lane_id: laneId, chat_id: chatId, pre_dispatch: true };
      };
      if (turn.stopped || activeTurns.get(laneId)!==turn) {
        turn.resolveDone();
        return {state:"stopped",lane_id:laneId,pre_dispatch:true};
      }
      if (sourceChat) {
        const readiness = await observeRemoteChat(sourceChat, null, {turn, accountId: dispatchAccountId});
        if (turn.stopped) return { state: "stopped", lane_id: laneId, pre_dispatch:true };
        if (readiness.ready_for_send !== true) {
          return rejectAdmission({ ...readiness, state: "error",
            error: readiness.error || "conversation_busy", detail: readiness.detail || "Destination readiness not established" });
        }
        if (readiness.current_node !== sourceHead || readiness.project_id !== (projectId || null)) {
          return rejectAdmission(selectionRejected("conversation_changed", "Destination changed before dispatch"));
        }
      }
      const authorityEntry = modelAuthorityCache.get(JSON.stringify([dispatchAccountId, catalogScope, selectionEpoch]));
      if (cachedAccountId !== dispatchAccountId || cachedUserId!==dispatchUserId || selectionEpoch !== accountIdentityEpoch ||
          authorityEntry?.value !== discovered || authorityEntry.until <= Date.now()) {
        return rejectAdmission(selectionRejected("model_authority_changed", "Account or model evidence changed before dispatch"));
      }
      if (turn.stopped || activeTurns.get(laneId) !== turn) {
        turn.resolveDone();
        return { state: "stopped", lane_id: laneId, pre_dispatch:true };
      }
      if (Date.now() < retryAfterUntil) {
        return rejectAdmission({ state: "error", error: "backend_http_429",
          detail: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()) });
      }
      if (opts.owner_receipt_nonce!=null) {
        const prepared=turn.prepared={parent_id:requestPayload.parent_message_id,
          inputs:requestPayload.messages.map(m=>({id:m.id,role:m.author.role})),selection};
        if (!await persistPreparation(laneId,opts.owner_receipt_nonce,prepared)) {
          return rejectAdmission(selectionRejected("native_preparation_unconfirmed",
            "Original native request was not durably acknowledged"));
        }
      }
      // The final durable preparation ACK is after awaited readiness.
      // Revalidate synchronous local identity immediately before dispatch.
      if (turn.stopped || activeTurns.get(laneId)!==turn) {
        turn.resolveDone();
        return {state:"stopped",lane_id:laneId,pre_dispatch:true};
      }
      if (accountIdentityEpoch!==selectionEpoch || cachedAccountId!==dispatchAccountId ||
          cachedUserId!==dispatchUserId || authorityEntry?.value!==discovered ||
          authorityEntry.until<=Date.now() || Date.now()<retryAfterUntil) {
        return rejectAdmission(selectionRejected("model_authority_changed","Owner changed during preparation"));
      }
      if (turn.ownerConflict) return rejectAdmission(selectionRejected("original_operation_conflict",
        "Original native evidence is contradictory"));
      turn.dispatched = true;
      const handle = await client.startCompletionStream({
        request: requestPayload,
        expectedAccountId: dispatchAccountId,
        ...(dispatchUserId ? { expectedIdentity:{accountId:dispatchAccountId,userId:dispatchUserId} } : {}),
        assertRequestCurrent: () => {
          if (turn.ownerConflict || turn.stopped || done || activeTurns.get(laneId)!==turn ||
              accountIdentityEpoch!==selectionEpoch || cachedAccountId!==dispatchAccountId ||
              cachedUserId!==dispatchUserId) {
            throw new Error("Original native request identity is no longer current");
          }
        },
        turnTraceId: newUuid(),
        ...observeCompletion,
        onComplete: (result) => {
          if (done) return;
          observeUsage(result?.usage);
          if (!turn.stopped && !turn.error) {
            if (result?.reason==="done") {
              settleItems();
              turn.completed=true;
            } else {
              turn.error={code:"native_completion_unconfirmed",
                detail:"Native completion did not report the successful done reason"};
            }
          }
          turn.resolveDone();
        },
        onError: (err) => {
          if (done) return;
          if (!turn.stopped) {
            const code = err?.errorCode || (err?.responseStatus ? `backend_http_${err.responseStatus}` : "completion_stream_error");
            const detail = err?.error || err?.message || String(err || "completion stream failed");
            const is429 = err?.responseStatus === 429 || String(code) === "backend_http_429";
            const retry_after = noteRetryAfter(err, is429);
            turn.error = {
              code: String(code),
              detail: truncate(String(detail), 512),
              ...(retry_after ? { retry_after } : {}),
            };
          }
          turn.resolveDone();
        },
      });
      if (handle && typeof handle === "object") {
        turn.requestId = handle.streamRequestId || null;
        turn.conduitToken = handle.prepareResponse?.conduit_token || null;
        if (turn.stopped) await stopSingleTurn(turn, client);
      }
    } catch (err) {
      turn.generating = false;
      const code = err?.errorCode || (err?.responseStatus ? `backend_http_${err.responseStatus}` : "completion_dispatch_failed");
      const is429 = err?.responseStatus === 429 || String(code) === "backend_http_429";
      const retry_after = noteRetryAfter(err, is429);
      turn.error = {
        code: String(code),
        detail: truncate(String(err && err.message ? err.message : err), 512),
        ...(retry_after ? { retry_after } : {}),
      };
      turn.resolveDone();
    }

    const waitMs = Math.max(0, Math.min(300000, Number(opts.wait_ms ?? 30000)));
    if (opts.push_events) {
      await turn.donePromise;
    } else if (waitMs > 0 && turn.generating) {
      let timer;
      try {
        await Promise.race([
          turn.donePromise,
          new Promise((resolve) => { timer = setTimeout(resolve, waitMs); }),
        ]);
      } finally {
        clearTimeout(timer);
      }
    }

    if (turn.error) {
      return {
        state: "error",
        lane_id: turn.laneId,
        error: turn.error.code,
        detail: turn.error.detail,
        pre_dispatch: !turn.dispatched,
        chat_id: turn.chatId,
        ...(turn.dispatched ? selectionReceipt : {}),
        ...(turn.error.retry_after ? { retry_after: turn.error.retry_after } : {}),
        ...(observedIdentity ? { account_id: observedIdentity } : {}),
      };
    }

    if (turn.stopped && !turn.dispatched) {
      return {state:"stopped",lane_id:laneId,chat_id:turn.chatId,pre_dispatch:true};
    }
    if (turn.generating) {
      return {
        state: "in_progress",
        lane_id: turn.laneId,
        chat_id: turn.chatId,
        message_id: turn.messageId,
        assistant_text: turn.assistantText,
        tool_calls: [],
        generating: true,
        account_id: observedIdentity,
        ...selectionReceipt,
      };
    }

    // Missing live output can only be recovered from the exact settled head.
    // Looking for the latest assistant after our input can cross a later user
    // turn and create a second output authority. Reuse historical recovery.
    const hasAnswerItem = [...turn.items.values()].some((item) =>
      item.kind === "answer" && typeof item.text === "string" && item.text.trim());
    if (turn.completed && !turn.stopped && !turn.publicOutputUnavailable &&
        !hasAnswerItem && !hasPublicNonAnswer(turn)) {
      const rd = turn.settlement?.message_id
        ? await observeHistoricalNative(turn.settlement,null,laneId,turn.chatId,false) : null;
      if (rd?.output_unavailable === false && typeof rd.assistant_text === "string" && rd.assistant_text.trim()) {
        const fid = `answer:${turn.settlement.message_id}`;
        turn.items.set(fid, {id:fid,kind:"answer",text:rd.assistant_text,committed:true});
        syncDerivedAssistantText();
      } else {
        // A native receipt proves cessation, not a successful blank reply.
        // The exact head read is shared by ordinary and prepared candidates.
        turn.publicOutputUnavailable = true;
        turn.publicOutputError = rd?.output_error || "native_public_output_unavailable";
        turn.publicOutputRetryAfter = rd?.output_retry_after || null;
      }
    }

    const normalizedItems = [];
    const summaryParts = [];
    const answerParts = [];
    for (const item of turn.items.values()) {
      if (!item.text) continue;
      if (item.kind === "reasoning_summary") {
        summaryParts.push(item.text);
        normalizedItems.push({ id: item.id, kind: "reasoning_summary", text: item.text });
      } else if (item.kind === "commentary") {
        normalizedItems.push({ id: item.id, kind: "commentary", text: item.text });
      } else if (item.kind === "answer") {
        answerParts.push(item.text);
        normalizedItems.push({ id: item.id, kind: "answer", text: item.text });
      }
    }

    const remoteHead = turn.lastNodeId || turn.messageId || null;
    const finalReasoningSummary = truncate(summaryParts.join("\n\n"));
    const finalAssistantText = truncate(answerParts.join("\n\n"));
    turn.assistantText = finalAssistantText;
    return {
      state: turn.stopped ? "stopped" : "settled",
      lane_id: turn.laneId,
      chat_id: turn.chatId,
      message_id: turn.messageId,
      ...(observedIdentity ? { account_id: observedIdentity } : {}),
      ...(remoteHead ? { remote_head: remoteHead } : {}),
      ...(turn.settlement ? { native_settlement: turn.settlement } : {}),
      native_completed:turn.completed,
      ...settledPublicOutput(turn),
      ...(temporaryCompletion(turn) ? {native_temporary_completion:temporaryCompletion(turn)} : {}),
      ...(turn.usage ? { usage: turn.usage } : {}),
      items: normalizedItems,
      reasoning_summary: finalReasoningSummary,
      tool_calls: [],
      generating: false,
      ...(turn.dispatched ? selectionReceipt : {}),
    };
  }

  function canonicalJsonValue(val) {
    if (Array.isArray(val)) return val.map(canonicalJsonValue);
    if (val && typeof val === "object") {
      const out = {};
      for (const k of Object.keys(val).sort()) {
        out[k] = canonicalJsonValue(val[k]);
      }
      return out;
    }
    return val;
  }

  function catalogAgreement(actions, tools) {
    if (!Array.isArray(actions) || !Array.isArray(tools) || actions.length !== tools.length) {
      return false;
    }
    return tools.every((tool) => {
      const matches = actions.filter((a) => a && a.name === tool.name);
      return (
        matches.length === 1 &&
        matches[0].params &&
        matches[0].params.type === "object" &&
        tool.inputSchema &&
        tool.inputSchema.type === "object" &&
        JSON.stringify(canonicalJsonValue(matches[0].params)) ===
          JSON.stringify(canonicalJsonValue(tool.inputSchema))
      );
    });
  }

  async function resolveChatGptAccounts(preferredAccountId) {
    const accounts = [];
    let ordering = [];
    const check = await apiFetch(accountCheckPath);
    if (check.ok && check.json && typeof check.json === "object") {
      if (Array.isArray(check.json.account_ordering)) {
        ordering = check.json.account_ordering.filter((x) => typeof x === "string" && x);
      }
      const map = check.json.accounts && typeof check.json.accounts === "object" ? check.json.accounts : {};
      for (const [key, entry] of Object.entries(map)) {
        if (key === "default" || !entry || typeof entry !== "object") continue;
        const acc = entry.account && typeof entry.account === "object" ? entry.account : {};
        const id = acc.account_id || key;
        if (!id || typeof id !== "string") continue;
        accounts.push({
          id,
          name: acc.name || null,
          structure: acc.structure || null,
          plan_type: acc.plan_type || (entry.entitlement && entry.entitlement.subscription_plan) || null,
          is_deactivated: Boolean(acc.is_deactivated),
        });
      }
    }
    if (!cachedAccountId) {
      const me = await apiFetch("/me");
      if (me.ok && me.json) {
        // Connector membership discovery must not establish a native
        // completion account by order. A native account id is direct evidence.
        if (modelToken(me.json.account_id)) setObservedAccount(me.json.account_id, modelToken(me.json.id));
      }
    }
    const explicit =
      typeof preferredAccountId === "string" && preferredAccountId.trim()
        ? preferredAccountId.trim()
        : null;
    const selected =
      explicit ||
      ordering.find((id) => accounts.some((a) => a.id === id && !a.is_deactivated)) ||
      (accounts.find((a) => !a.is_deactivated) && accounts.find((a) => !a.is_deactivated).id) ||
      cachedAccountId ||
      null;
    return { accountId: selected, accounts, ordering };
  }

  async function verifiedNativeAccountForUser(userId) {
    // Membership and ordering alone do not identify the AppHost account.
    const { accounts } = await resolveChatGptAccounts();
    const candidates = new Set(accounts.filter(account => !account.is_deactivated).map(account => account.id));
    const verified = (await Promise.all(Array.from(candidates, async id => {
      const scoped = await apiFetch("/me", {
        headers: { "X-OpenAI-Expected-Account-Id": id },
      });
      return scoped.ok && scoped.json?.id === userId ? id : null;
    }))).filter(Boolean);
    return verified.length === 1 ? verified[0] : null;
  }

  function connectorHeaders(accountId, sku) {
    const headers = {
      "OAI-Product-Sku": typeof sku === "string" && sku.trim() ? sku.trim() : "CONNECTOR_SETTING",
    };
    if (accountId) {
      headers["ChatGPT-Account-Id"] = accountId;
      headers["ChatGPT-Account-ID"] = accountId;
    }
    return headers;
  }

  async function invalidateConnectorQueries() {
    try {
      const scope = findAppScope();
      if (scope && scope.queryClient && typeof scope.queryClient.invalidateQueries === "function") {
        await scope.queryClient.invalidateQueries();
        return true;
      }
    } catch (_) {}
    return false;
  }

  function isVisibleConnectorLink(link) {
    return Boolean(
      link &&
      link.visibility !== "HIDDEN" &&
      !(typeof link.id === "string" && link.id.startsWith("implicit_link"))
    );
  }

  async function fetchAccessibleConnectorDetails(headers, includeDetails) {
    const linksRes = await apiFetch(
      "/aip/connectors/links/list_accessible",
      {
        method: "POST",
        headers,
        body: JSON.stringify({ principals: [], link_refresh_strategy: "BLOCKING" }),
      },
      20000
    );
    const rawLinks =
      linksRes.ok && linksRes.json && Array.isArray(linksRes.json.links) ? linksRes.json.links : [];
    const visibleLinks = rawLinks.filter(isVisibleConnectorLink);
    const connectors = [];
    let lookupError = linksRes.ok ? null : linksRes;
    if (includeDetails) {
      const seen = new Set();
      for (const link of visibleLinks.slice(0, 40)) {
        const cid = link.connector_id;
        if (!cid || seen.has(cid)) continue;
        seen.add(cid);
        const det = await apiFetch(
          `/aip/connectors/${encodeURIComponent(cid)}?include_actions=true`,
          { method: "GET", headers },
          15000
        );
        if (det.ok && det.json) {
          const c = det.json;
          connectors.push({
            id: c.id || cid,
            name: c.name || link.name || "",
            description: c.description || "",
            connector_type: c.connector_type || null,
            tunnel_id: c.tunnel_id || null,
            mcp_url: c.mcp_url || null,
            link_id: link.id || null,
            auth_status: link.auth_status || null,
            actions: Array.isArray(c.actions)
              ? c.actions.map((a) => ({ name: a.name, params: a.params || null }))
              : [],
          });
        } else {
          lookupError ??= det;
          connectors.push({
            id: cid,
            name: link.name || "",
            link_id: link.id || null,
            auth_status: link.auth_status || null,
            detail_status: det.status,
          });
          if (det.error === "local_rate_limit" || det.status === 429) break;
        }
      }
    }
    return {
      lookupError,
      linksStatus: linksRes.status,
      linksOk: linksRes.ok,
      linksError: linksRes.ok ? null : linksRes.text,
      links: visibleLinks.map((l) => ({
        id: l.id || null,
        connector_id: l.connector_id || null,
        name: l.name || null,
        auth_status: l.auth_status || null,
        auth_type: l.auth_type || null,
      })),
      connectors,
    };
  }

  async function listConnectors(opts = {}) {
    const { accountId, accounts } = await resolveChatGptAccounts(opts.account_id);
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);

    const tunnelsRes = await apiFetch("/aip/connectors/mcp/tunnels", { method: "GET", headers }, 15000);
    const tunnels =
      tunnelsRes.ok && tunnelsRes.json && Array.isArray(tunnelsRes.json.tunnels)
        ? tunnelsRes.json.tunnels
        : [];
    const includeDetails = opts.include_details !== false;
    const accessible = await fetchAccessibleConnectorDetails(headers, includeDetails);

    return {
      state: "ok",
      account_id: accountId,
      sku,
      accounts,
      tunnels_status: tunnelsRes.status,
      tunnels,
      ...(tunnelsRes.ok ? {} : { tunnels_error: tunnelsRes.text }),
      links_status: accessible.linksStatus,
      ...(accessible.linksError ? { links_error: accessible.linksError } : {}),
      links: accessible.links,
      connectors: accessible.connectors,
    };
  }

  async function refreshAndProbeConnector({ connectorId, linkId, headers, expectedName }) {
    const refreshRes = await apiFetch(
      "/aip/connectors/mcp/refresh_actions",
      {
        method: "POST",
        headers,
        body: JSON.stringify({ link_id: linkId }),
      },
      30000
    );
    const cacheInvalidated = await invalidateConnectorQueries();

    const probeRes = await apiFetch(
      "/ecosystem/call_mcp",
      {
        method: "POST",
        headers,
        body: JSON.stringify({
          app_uri: `connectors://${connectorId}`,
          launcher_host: "chatgpt",
          method: "tools/list",
          params: {},
        }),
      },
      30000
    );
    const liveTools =
      probeRes.ok && probeRes.json && Array.isArray(probeRes.json.tools)
        ? probeRes.json.tools
        : null;

    let after = null;
    for (let i = 0; i < 4; i++) {
      const det = await apiFetch(
        `/aip/connectors/${encodeURIComponent(connectorId)}?include_actions=true`,
        { method: "GET", headers },
        15000
      );
      if (det.ok && det.json) {
        after = det.json;
        if (
          liveTools &&
          Array.isArray(after.actions) &&
          catalogAgreement(after.actions, liveTools)
        ) {
          break;
        }
      }
      if (i < 3) {
        await new Promise((r) => setTimeout(r, 500 * (i + 1)));
      }
    }

    const actions = after && Array.isArray(after.actions) ? after.actions : [];
    const agreement = liveTools ? catalogAgreement(actions, liveTools) : false;
    return {
      refresh_ok: refreshRes.ok,
      refresh_status: refreshRes.status,
      ...(refreshRes.ok ? {} : { refresh_error: refreshRes.text }),
      cache_invalidated: cacheInvalidated,
      probe_ok: probeRes.ok && Array.isArray(liveTools),
      probe_status: probeRes.status,
      ...(probeRes.ok ? {} : { probe_error: probeRes.text }),
      name: (after && after.name) || expectedName || null,
      tunnel_id: (after && after.tunnel_id) || null,
      actions: actions.map((a) => ({ name: a.name, params: a.params || null })),
      live_tools: liveTools
        ? liveTools.map((t) => ({ name: t.name, inputSchema: t.inputSchema || null }))
        : [],
      schema_agreement: agreement,
    };
  }

  async function registerConnector(opts = {}) {
    const name = typeof opts.name === "string" ? opts.name.trim() : "";
    const tunnelId = typeof opts.tunnel_id === "string" ? opts.tunnel_id.trim() : "";
    const description =
      typeof opts.description === "string" ? opts.description.trim() : "";
    if (!name || name.length > 120) {
      return { state: "error", error: "invalid_connector_name", detail: "name must be 1..=120 chars" };
    }
    if (!/^tunnel_(?:[a-z0-9]{4}_)?[a-z0-9]{32}$/.test(tunnelId)) {
      return { state: "error", error: "invalid_tunnel_id", detail: "tunnel_id must match tunnel_[xxxx_]<32-alnum>" };
    }

    const { accountId } = await resolveChatGptAccounts(opts.account_id);
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);

    const accessible = await fetchAccessibleConnectorDetails(headers, true);
    if (accessible.lookupError) return backendFailure(accessible.lookupError);
    let existing = accessible.connectors.find((c) => c.tunnel_id === tunnelId) || null;
    if (!existing) {
      const nameConflict = accessible.connectors.find(
        (c) => typeof c.name === "string" && c.name.trim() === name && c.tunnel_id !== tunnelId
      );
      if (nameConflict) {
        return {
          state: "error",
          error: "name_conflict",
          detail: `connector named '${name}' already exists for a different target`,
          existing_connector_id: nameConflict.id,
          existing_tunnel_id: nameConflict.tunnel_id || null,
        };
      }
    }

    let connectorId = existing ? existing.id : null;
    let created = false;
    let alreadyExisted = Boolean(existing);
    if (!connectorId) {
      const createRes = await apiFetch(
        "/aip/connectors/mcp",
        {
          method: "POST",
          headers,
          body: JSON.stringify({
            name,
            description,
            tunnel_id: tunnelId,
            logo_url: null,
            auth_request: {
              supported_auth: [{ type: "NONE" }],
            },
          }),
        },
        30000
      );
      if (!createRes.ok || !createRes.json || !createRes.json.connector || !createRes.json.connector.id) {
        if (createRes.error === "local_rate_limit" || createRes.status === 429) return backendFailure(createRes);
        return {
          state: "error",
          error: `connector_create_http_${createRes.status}`,
          status: createRes.status,
          account_id: accountId,
          detail: createRes.text,
        };
      }
      connectorId = createRes.json.connector.id;
      created = true;
    }

    let linkId = existing ? existing.link_id : null;
    let authStatus = existing ? existing.auth_status : null;
    let linked = false;
    const linkCheck = await apiFetch(
      `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
      { method: "GET", headers },
      15000
    );
    if (linkCheck.ok && linkCheck.json && linkCheck.json.link && linkCheck.json.link.id) {
      linkId = linkCheck.json.link.id;
      authStatus = linkCheck.json.link.auth_status || authStatus;
    } else {
      if (linkCheck.error === "local_rate_limit" || linkCheck.status === 429) {
        return { ...backendFailure(linkCheck), connector_id: connectorId, created };
      }
      const noauthRes = await apiFetch(
        "/aip/connectors/links/noauth",
        {
          method: "POST",
          headers,
          body: JSON.stringify({
            connector_id: connectorId,
            name,
            action_names: [],
          }),
        },
        20000
      );
      if (!noauthRes.ok) {
        if (noauthRes.error === "local_rate_limit" || noauthRes.status === 429) {
          return { ...backendFailure(noauthRes), connector_id: connectorId, created };
        }
        return {
          state: "error",
          error: `connector_link_http_${noauthRes.status}`,
          status: noauthRes.status,
          account_id: accountId,
          connector_id: connectorId,
          created,
          detail: noauthRes.text,
        };
      }
      linked = true;
      linkId = (noauthRes.json && (noauthRes.json.id || (noauthRes.json.link && noauthRes.json.link.id))) || null;
      const recheck = await apiFetch(
        `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
        { method: "GET", headers },
        15000
      );
      if (recheck.ok && recheck.json && recheck.json.link) {
        linkId = recheck.json.link.id || linkId;
        authStatus = recheck.json.link.auth_status || authStatus;
      }
    }

    if (opts.refresh === false || !linkId) {
      const cacheInvalidated = await invalidateConnectorQueries();
      return {
        state: "ok",
        account_id: accountId,
        created,
        already_existed: alreadyExisted,
        linked,
        connector_id: connectorId,
        name,
        tunnel_id: tunnelId,
        link_id: linkId,
        auth_status: authStatus,
        cache_invalidated: cacheInvalidated,
      };
    }

    const verified = await refreshAndProbeConnector({
      connectorId,
      linkId,
      headers,
      expectedName: name,
    });
    return {
      state: verified.refresh_ok && verified.probe_ok && verified.schema_agreement ? "ok" : "degraded",
      account_id: accountId,
      created,
      already_existed: alreadyExisted,
      linked,
      connector_id: connectorId,
      name: verified.name || name,
      tunnel_id: verified.tunnel_id || tunnelId,
      link_id: linkId,
      auth_status: authStatus,
      ...verified,
    };
  }

  async function refreshConnector(opts = {}) {
    const connectorId = typeof opts.connector_id === "string" ? opts.connector_id.trim() : "";
    if (!connectorId) {
      return { state: "error", error: "connector_id_required", detail: "connector_id is required" };
    }
    const { accountId } = await resolveChatGptAccounts(opts.account_id);
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);

    const beforeRes = await apiFetch(
      `/aip/connectors/${encodeURIComponent(connectorId)}?include_actions=true`,
      { method: "GET", headers },
      15000
    );
    if (!beforeRes.ok || !beforeRes.json) {
      return {
        state: "error",
        error: `connector_get_http_${beforeRes.status}`,
        status: beforeRes.status,
        account_id: accountId,
        connector_id: connectorId,
        detail: beforeRes.text,
      };
    }

    let linkId = null;
    let authStatus = null;
    const linkRes = await apiFetch(
      `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
      { method: "GET", headers },
      15000
    );
    if (linkRes.ok && linkRes.json && linkRes.json.link && linkRes.json.link.id) {
      linkId = linkRes.json.link.id;
      authStatus = linkRes.json.link.auth_status || null;
    } else if (opts.link_if_missing === true) {
      const noauthRes = await apiFetch(
        "/aip/connectors/links/noauth",
        {
          method: "POST",
          headers,
          body: JSON.stringify({
            connector_id: connectorId,
            name: beforeRes.json.name || connectorId,
            action_names: [],
          }),
        },
        20000
      );
      if (noauthRes.ok && noauthRes.json) {
        linkId = noauthRes.json.id || (noauthRes.json.link && noauthRes.json.link.id) || null;
      }
    }
    if (!linkId) {
      return {
        state: "error",
        error: "connector_not_linked",
        account_id: accountId,
        connector_id: connectorId,
        detail: linkRes.text || "connector has no active link",
      };
    }

    const verified = await refreshAndProbeConnector({
      connectorId,
      linkId,
      headers,
      expectedName: beforeRes.json.name || null,
    });
    return {
      state: verified.refresh_ok && verified.probe_ok && verified.schema_agreement ? "ok" : "degraded",
      account_id: accountId,
      connector_id: connectorId,
      link_id: linkId,
      auth_status: authStatus,
      ...verified,
    };
  }

  globalThis.__termuxChatGptDriver = {
    selectionAuthorityVersion: 10,
    titleAuthorityVersion: 2,
    ackNativePreparation,
    fenceNativeAttempts,
    status,
    listChats,
    readChat,
    renameChat,
    listProjects,
    readProject,
    createProject,
    sendMessage,
    observeChat,
    stopGeneration,
    listConnectors,
    registerConnector,
    refreshConnector,
  };
  return { installed: true };
})();

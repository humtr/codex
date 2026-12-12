// Clean-room greenfield page driver for the official Linux ChatGPT Desktop app.
//
// Injected into the ChatGPT renderer page via CDP Runtime.evaluate.
// Zero app file modification; zero legacy app_bridge.js / DDPE / MCP coupling;
// zero hardcoded chunk hashes or minified symbol names; zero DOM clicking or
// computer-use automation.
//
// Architecture:
// - Authenticated REST reads/mutations:
//     * On `app://-` (Electron ChatGPT Desktop): app-owned `appServices.httpFetch`
//       discovered via Rspack module export (with `X-OpenAI-Attach-Auth: 1`).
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
  const MAX_FINAL_BYTES = 1024 * 1024;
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

  let cachedAppServicesOwner = null;

  async function findAppHttpService(cancelled) {
    let owner = cachedAppServicesOwner;
    if (!owner) {
      const wpReq = await findWebpackRequire(cancelled);
      if (cancelled?.() || !wpReq?.m) return null;
      const candidates = Object.entries(wpReq.m).filter(([, factory]) => {
        if (typeof factory !== "function") return false;
        const source = Function.prototype.toString.call(factory);
        return ["appHost", "appServices", "setAppHost", "setAppServices"].every((name) =>
          new RegExp(`\\b${name}\\s*:`).test(source)
        );
      });
      if (candidates.length !== 1) return null;
      owner = wpReq(candidates[0][0]);
      if (
        typeof owner?.setAppHost !== "function" ||
        typeof owner?.setAppServices !== "function"
      ) {
        return null;
      }
      cachedAppServicesOwner = owner;
    }
    const service = owner.appServices?.httpFetch;
    if (typeof service?.fetch !== "function" || typeof service?.cancel !== "function") {
      return null;
    }
    return service;
  }

  const monotonicNow = () => globalThis.performance.now();
  const fetchTimeout = message => Object.assign(new Error(message), { deadline: true });

  async function waitForAppHttpService(untilMs, operation, cancelled) {
    for (;;) {
      operation?.check();
      if (cancelled?.()) return null;
      const service = await findAppHttpService(cancelled);
      if (cancelled?.()) return null;
      if (service) return service;
      const remaining = untilMs - monotonicNow();
      if (remaining <= 0) return null;
      await new Promise((r) => setTimeout(r, Math.min(150, remaining)));
    }
  }

  // Renderer-lifetime observations at actual call boundaries. AppHost or browser
  // responses and native stream callbacks are not proof of upstream HTTP or inference.
  const transportCounts = {rest_fetch_calls:0, rest_status_429:0, native_start_calls:0, native_status_429_events:0};

  function responseEvidence(status, headers, operation, failed = status < 200 || status >= 300) {
    if (status === 429) transportCounts.rest_status_429++;
    const received_at = Date.now();
    const headerSource = !Array.isArray(headers) && typeof headers?.entries === "function"
      ? Array.from(headers.entries()) : headers;
    const evidence = { status, received_at, retry_after: extractRetryAfter(headerSource) };
    if (failed) {
      evidence.retry_after = noteRetryAfter(evidence, status === 429, evidence.received_at) ?? evidence.retry_after;
    }
    if (operation) operation.response = evidence;
    return evidence;
  }

  function projectTimeout(operation) {
    const evidence = operation.response;
    if (evidence?.status >= 200 && evidence.status < 300) {
      noteRetryAfter(evidence, false, evidence.received_at);
    }
    return { ok:false, status:0, error:"project_deadline_exceeded", json:null,
      text:"AppHost project operation deadline expired", retry_after:evidence?.retry_after };
  }

  async function appHostFetch(path, options, endAt, operation, cancelled) {
    let service, requestId, request, result, reader, timer, evidence;
    const withDeadline = (promise, message) => {
      if (operation) return Promise.race([
        promise, operation.expired.then(() => { throw fetchTimeout(message); }),
      ]);
      clearTimeout(timer);
      const remaining = endAt - monotonicNow();
      if (remaining <= 0) return Promise.reject(fetchTimeout(message));
      return Promise.race([
        promise,
        new Promise((_, reject) => {
          timer = setTimeout(() => reject(fetchTimeout(message)), remaining);
        }),
      ]);
    };
    try {
      service = await withDeadline(
        waitForAppHttpService(Math.min(endAt, monotonicNow() + 8000), operation, cancelled),
        "app_host_fetch_timeout"
      );
      if (cancelled?.()) return cancelledRead();
      if (!service) throw new Error("app_host_http_service_unavailable");
      const init = {
        url: path,
        method: (options.method || "GET").toUpperCase(),
        headers: {
          "X-OpenAI-Attach-Auth": "1",
          Accept: "application/json",
          ...(options.body != null ? { "Content-Type": "application/json" } : {}),
          ...(options.headers || {}),
        },
        returnErrorResponse: true,
        ...(options.body != null
          ? { body: typeof options.body === "string" ? options.body : JSON.stringify(options.body) }
          : {}),
      };
      const id = newUuid();
      if (operation) operation.dispatch();
      else if (monotonicNow() >= endAt) throw fetchTimeout("app_host_fetch_timeout");
      if (cancelled?.()) return cancelledRead();
      requestId = id;
      transportCounts.rest_fetch_calls++;
      request = service.fetch(requestId, init);
      result = await withDeadline(request, "app_host_fetch_timeout");
      if (result && typeof result === "object" && "response" in result) {
        const response = result.response;
        evidence = responseEvidence(Number(response.status), response.headers, operation);
        let text = "";
        if (response.body) {
          reader = response.body.getReader();
          text = await withDeadline(
            (async () => {
              const chunks = [];
              let bytes = 0;
              for (;;) {
                const part = await reader.read();
                operation?.check();
                if (part.done) break;
                bytes += part.value.byteLength;
                if (bytes > MAX_RESPONSE_BYTES) throw new Error("response_too_large");
                chunks.push(part.value);
              }
              return decodeUtf8Chunks(chunks);
            })(),
            "app_host_body_timeout"
          );
        }
        let json = null;
        try {
          json = text ? JSON.parse(text) : null;
        } catch (_) {
          json = null;
        }
        return { ...evidence, ok: evidence.status >= 200 && evidence.status < 300,
          json, text: truncate(text, 4096) };
      }
      if (result && typeof result === "object" && result.responseType === "error") {
        evidence = responseEvidence(Number(result.responseStatus ?? result.status ?? 0), result, operation, true);
        return {
          ...evidence,
          ok: false,
          json: null,
          text: truncate(String(result.error || result.errorCode || "fetch_error"), 1024),
          ...(typeof result.errorCode === "string" ? {native_error_code: result.errorCode} : {}),
        };
      }
      return {
        ok: false,
        status: 0,
        json: null,
        text: truncate(`unexpected_app_host_response: ${JSON.stringify(result)}`, 512),
      };
    } catch (err) {
      if (operation && err?.deadline) throw err;
      return {
        ok: false,
        status: 0,
        retry_after: evidence?.retry_after,
        json: null,
        error:
          err && err.message === "response_too_large"
            ? "response_too_large"
            : "app_host_fetch_failed",
        text: truncate(String(err && err.message ? err.message : err), 512),
      };
    } finally {
      clearTimeout(timer);
      for (const release of [
        () => reader?.cancel(),
        () => reader?.releaseLock(),
        () => requestId && service?.cancel(requestId),
        () => result?.[Symbol.dispose]?.(),
        () => request?.[Symbol.dispose]?.(),
      ]) {
        try {
          Promise.resolve(release()).catch(() => {});
        } catch (_) {}
      }
    }
  }
  let cachedCompletionClient = null;
  // Cache only immutable native export descriptors, never an account value.
  let nativeAuthOwner = null;
  const activeTurns = new Map(); // laneId -> turn state (supports multi-lane parallel execution)
  const MAX_TRACKED_TURNS = 32;
  const MAX_CONCURRENT_GENERATING = 8;

  function generatingTurns() {
    return [...activeTurns.values()].filter(turn => turn.state === "in_progress");
  }

  function pruneSettledTurns() {
    if (activeTurns.size <= MAX_TRACKED_TURNS) return;
    const latest = [...activeTurns.values()].at(-1);
    for (const [key, turn] of activeTurns.entries()) {
      if (activeTurns.size <= MAX_TRACKED_TURNS) break;
      if (isTerminalTurn(turn) && turn !== latest) {
        activeTurns.delete(key);
      }
    }
  }

  function findTrackedTurn({ laneId, chatId, preferGenerating = true } = {}) {
    if (laneId) {
      const turn = activeTurns.get(laneId);
      return turn && (!chatId || turn.chatId === chatId) ? turn : null;
    }
    if (chatId) {
      let latestMatch = null;
      for (const t of activeTurns.values()) {
        if (t.chatId === chatId) {
          if (preferGenerating && t.state === "in_progress") return t;
          latestMatch = t;
        }
      }
      return latestMatch;
    }
    if (preferGenerating) {
      const active = generatingTurns();
      if (active.length > 0) return active[active.length - 1];
    }
    return [...activeTurns.values()].at(-1) || null;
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

  // RFC 9110 HTTP-date, including both obsolete wire formats. Do not let
  // Date.parse normalize invalid calendar dates or accept non-HTTP dates.
  function httpDateDeadline(value, receivedAt) {
    const imf = /^(?<weekday>[A-Z][a-z]{2}), (?<day>\d{2}) (?<month>[A-Z][a-z]{2}) (?<year>\d{4}) (?<time>\d{2}:\d{2}:\d{2}) GMT$/.exec(value);
    const rfc850 = !imf && /^(?<weekday>[A-Z][a-z]+), (?<day>\d{2})-(?<month>[A-Z][a-z]{2})-(?<year>\d{2}) (?<time>\d{2}:\d{2}:\d{2}) GMT$/.exec(value);
    const parts = (imf || rfc850 || /^(?<weekday>[A-Z][a-z]{2}) (?<month>[A-Z][a-z]{2}) (?<day>\d{2}| \d) (?<time>\d{2}:\d{2}:\d{2}) (?<year>\d{4})$/.exec(value))?.groups;
    if (!parts) return NaN;
    const month = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"].indexOf(parts.month);
    const day = Number(parts.day);
    const [hour, minute, second] = parts.time.split(":").map(Number);
    if (month < 0 || day < 1 || hour > 23 || minute > 59 || second > 60 ||
        (second === 60 && (hour !== 23 || minute !== 59))) return NaN;
    let year = Number(parts.year);
    const dateFor = y => new Date(Date.UTC(y, month, day, hour, minute, Math.min(second, 59)));
    if (rfc850) {
      const limit = new Date(receivedAt);
      limit.setUTCFullYear(limit.getUTCFullYear() + 50);
      year += Math.floor(limit.getUTCFullYear() / 100) * 100;
      if (dateFor(year).getTime() + (second === 60 ? 1000 : 0) > limit.getTime()) year -= 100;
    }
    const date = dateFor(year);
    const weekday = ["Sunday","Monday","Tuesday","Wednesday","Thursday","Friday","Saturday"][date.getUTCDay()];
    if (year < 1900 || date.getUTCFullYear() !== year || date.getUTCMonth() !== month ||
        date.getUTCDate() !== day || parts.weekday !== (rfc850 ? weekday : weekday?.slice(0, 3))) return NaN;
    // JS has no leap-second representation; the next UTC second is its deadline.
    return date.getTime() + (second === 60 ? 1000 : 0);
  }

  function noteRetryAfter(source, isRateLimited = false, receivedAt = Date.now()) {
    const retryAfter = extractRetryAfter(source);
    if (retryAfter) {
      const deadline = /^\d+$/.test(retryAfter)
        ? receivedAt + Number(retryAfter) * 1000
        : httpDateDeadline(retryAfter, receivedAt);
      if (Number.isFinite(deadline)) {
        retryAfterUntil = Math.max(retryAfterUntil, deadline);
        return retryAfter;
      }
    }
    if (isRateLimited) {
      const deadline = receivedAt + DEFAULT_429_COOLDOWN_SECS * 1000;
      retryAfterUntil = Math.max(retryAfterUntil, deadline);
      return String(DEFAULT_429_COOLDOWN_SECS);
    }
    return null;
  }

  function requestBudget(burst, refillMs, minute, maxPaceMs = 1500) {
    let tokens = burst;
    let updated = monotonicNow();
    const admitted = [];
    let waited = 0;
    let pacing = false;
    let rejected = 0;
    const inspect = () => {
      const now = Math.max(updated, monotonicNow());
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
    const acquire = async (isCancelled = null, expired) => {
      const cancelled = () => isCancelled && isCancelled();
      let admission = inspect();
      if (cancelled()) return { state: "stopped", cancelled: true };
      // One refill fits the pacing window. Reserve that opportunity instead of
      // waking several callers for the same token or allowing a later steal.
      if (pacing) return reject(Math.max(1, admission.wait + refillMs));
      if (admission.wait > 0) {
        if (admission.minuteWait > 0 || admission.wait > maxPaceMs) return reject(admission.wait);
        pacing = true;
        waited++;
        let timer;
        try {
          const refill = new Promise(resolve => {
            timer = setTimeout(resolve, Math.ceil(admission.wait));
          });
          await (expired ? Promise.race([refill, expired]) : refill);
          admission = inspect();
          if (cancelled()) return { state: "stopped", cancelled: true };
          if (admission.wait > 0) return reject(admission.wait);
        } finally {
          clearTimeout(timer);
          pacing = false;
        }
      }
      if (Date.now() < retryAfterUntil) return {
        ok: false, status: 429, error: "backend_http_429", json: null,
        text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()),
      };
      tokens--;
      admitted.push(admission.now);
      return null;
    };
    return {
      acquire,
      status: () => ({ burst, refill_per_sec: 1000 / refillMs, per_minute: minute, waited, rejected }),
    };
  }

  // Permit one full read refill; ordinary sequential pagination must not
  // fail solely because it exhausted the initial burst.
  const readBudget = requestBudget(5, 2000, 25, 2000);
  const sendBudget = requestBudget(3, 5000, 10);
  const sharedReads = new Map();
  const accountCheckPath = "/accounts/check/v4-2023-04-27";

  const cancelledRead = () => ({ok:false, status:0, json:null,
    error:"chatgpt_generation_stopped", text:"stopped before read dispatch"});

  function apiFetch(path, options = {}, timeoutMs = 15000, operation, cancelled) {
    operation?.check();
    if (cancelled?.()) return Promise.resolve(cancelledRead());
    const method = (options.method || "GET").toUpperCase();
    const scope = options.headers?.["X-OpenAI-Expected-Account-Id"];
    const exempt = path === "/stop_conversation" || (path === "/me" && !scope);
    if (path !== "/stop_conversation" && Date.now() < retryAfterUntil) {
      return Promise.resolve({
        ok: false, status: 429, error: "backend_http_429", json: null,
        text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()),
      });
    }
    const coalesce = method === "GET" && options.body == null &&
      (!options.headers || Object.keys(options.headers).length === 1 && scope) &&
      (/^\/conversation\/[^/]+$/.test(path) ||
        Boolean(scope) && (path === modelPath(false) || path === modelPath(true)));
    // Only identical in-flight graph/catalog reads share one request.
    // Project absence must be fresh after the name lock, never shared here.
    const key = JSON.stringify([scope || null, path]);
    if (coalesce && sharedReads.has(key)) {
      const shared = sharedReads.get(key);
      shared.waiters.push(cancelled);
      return shared.promise;
    }
    const waiters = [cancelled];
    const allCancelled = () => waiters.every(waiter => waiter?.() === true);
    const readOnly = method === "GET" || path === "/aip/connectors/links/list_accessible" ||
      path === "/ecosystem/call_mcp";
    const run = async () => {
      if (allCancelled()) return cancelledRead();
      if (!exempt) {
        const limited = await (readOnly ? readBudget : sendBudget).acquire(
          () => allCancelled() || operation?.cancelled?.(), operation?.expired);
        operation?.check();
        if (allCancelled()) return cancelledRead();
        if (limited) return limited;
        if (Date.now() < retryAfterUntil) {
          return {
            ok: false, status: 429, error: "backend_http_429", json: null,
            text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()),
          };
        }
      }
      return fetchBackend(path, options, operation?.deadline ?? monotonicNow() + timeoutMs, operation, allCancelled);
    };
    const request = run();
    if (!coalesce) return request;
    const shared = {waiters, promise: request.finally(() => sharedReads.delete(key))};
    sharedReads.set(key, shared);
    return shared.promise;
  }

  function backendFailure(res, error = res.error || `backend_http_${res.status}`, detail = res.text) {
    // HTTP failures and error envelopes are handled by fetchBackend; shape
    // failures discovered by the response owner honor the same server deadline.
    if (res.ok) noteRetryAfter(res, false, res.received_at);
    return { state: "error", error, ...(detail === null ? {} : {detail}),
      ...(res.native_error_code ? {native_error_code: res.native_error_code} : {}),
      ...(res.retry_after ? { retry_after: res.retry_after } : {}) };
  }

  async function fetchBackend(path, options, deadline, operation, cancelled) {
    let result;
    if (isElectronAppOrigin()) {
      result = await appHostFetch(path, options, deadline, operation, cancelled);
    } else {
      const apiBase =
        location && location.protocol === "https:"
          ? "/backend-api"
          : "https://chatgpt.com/backend-api";
      const controller = operation?.controller ?? new AbortController();
      const timer = operation ? null : setTimeout(() => controller.abort(), Math.max(0, deadline - monotonicNow()));
      let evidence;
      try {
        operation?.dispatch();
        if (cancelled?.()) return cancelledRead();
        transportCounts.rest_fetch_calls++;
        const resp = await fetch(`${apiBase}${path}`, {
          credentials: "include",
          headers: {
            "Content-Type": "application/json",
            ...(options.headers || {}),
          },
          ...options,
          signal: controller.signal,
        });
        evidence = responseEvidence(resp.status, resp.headers, operation);
        const text = await resp.text();
        let json = null;
        try {
          json = text ? JSON.parse(text) : null;
        } catch (_) {}
        result = { ...evidence, ok: resp.ok, json, text: truncate(text, 4096) };
      } catch (err) {
        operation?.check();
        result = {
          ok: false, status: 0, json: null, retry_after: evidence?.retry_after,
          text: truncate(String(err && err.message ? err.message : err), 512),
        };
      } finally {
        clearTimeout(timer);
      }
    }

    operation?.check();
    // Keep transport success distinct from evidence of semantic success.
    result.http_ok = result.ok;
    const original = result.json?.error;
    if (result.ok && original != null) {
      result.ok = false;
      result.error = "backend_semantic_error";
      result.text = truncate(typeof original === "string" ? original : JSON.stringify(original), 512);
      noteRetryAfter(result, false, result.received_at);
    }
    if (operation) operation.response = undefined;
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
  async function findWebpackRequire(cancelled) {
    if (typeof globalThis.__termuxWebpackRequire === "function") {
      return globalThis.__termuxWebpackRequire;
    }
    if (!document) return null;
    const scripts = [...document.querySelectorAll('script[type="module"][src]')];
    for (const s of scripts) {
      if (cancelled?.()) return null;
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
  async function ensureCompletionClient(waitMs = 0, cancelled) {
    if (isCompletionClient(globalThis.__termuxMockCompletionClient)) {
      return globalThis.__termuxMockCompletionClient;
    }
    if (isCompletionClient(cachedCompletionClient)) {
      return cachedCompletionClient;
    }

    const tryOnce = async () => {
      if (cancelled?.()) return null;
      const scope = findAppScope();
      if (!scope) return null;
      const wpReq = await findWebpackRequire(cancelled);
      if (cancelled?.() || !wpReq || !wpReq.m) return null;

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
            if (cancelled?.()) return null;
            if (![...loadedUrls].some((u) => u.includes(`/${cid}.`))) break;
            try {
              await wpReq.e(cid);
            } catch (_) {}
            if (cancelled?.()) return null;
            found = searchLoadedModules();
            if (found) return found;
          }
        } catch (_) {}
      }
      return null;
    };

    const first = await tryOnce();
    if (cancelled?.() || first || waitMs <= 0) return first;
    const deadline = Date.now() + waitMs;
    while (!cancelled?.() && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 400));
      if (cancelled?.()) return null;
      const hit = await tryOnce();
      if (hit) return hit;
    }
    return null;
  }

  function normalizeThinkingEffort(modelSlug, rawEffort) {
    if (!rawEffort || typeof rawEffort !== "string") return { ok: true, wire: undefined };
    const slug = String(modelSlug || "").toLowerCase();
    const key = rawEffort.trim().toLowerCase();
    const map = {
      none: "zero",
      zero: "zero",
      minimal: "min",
      min: "min",
      low: "min",
      medium: "standard",
      standard: "standard",
      high: "extended",
      extended: "extended",
      xhigh: "xhigh",
      max: "max",
      ultra: "ultra",
    };
    const mapped = map[key];
    if (!mapped) {
      return { ok: false, detail: `unsupported reasoning_effort '${rawEffort}'` };
    }
    if (slug.includes("instant")) {
      if (mapped !== "zero") {
        return {
          ok: false,
          detail: `instant model '${modelSlug}' does not support reasoning_effort '${rawEffort}'`,
        };
      }
      return { ok: true, wire: undefined };
    }
    return { ok: true, wire: mapped };
  }

  function graphSelection(graph) {
    const branch = selectedBranch(graph);
    if (!branch.reached) return {};
    const metadata = [...branch.nodes].reverse()
      .filter(({message}) => message?.author?.role === "assistant" && !message.metadata?.is_error)
      .map(({message}) => message.metadata).filter(Boolean);
    const selection = m => m.requested_model_slug || m.default_model_slug || m.model_slug;
    const selected = graph.default_model_slug || metadata.map(selection).find(Boolean);
    const last = metadata.find(m => selection(m));
    const priorEffort = selection(last || {}) === selected ? last?.thinking_effort ?? last?.reasoning_effort : null;
    return { model: typeof selected === "string" && selected.trim() ? selected : null,
      effort: priorEffort };
  }

  function modelPath(project) {
    return `/models?iim=false&include_icons=false&is_gizmo=${project}`;
  }

  function modelCatalogFailure(res) {
    if (!res.ok) return backendFailure(res, res.http_ok ? "model_catalog_invalid" : undefined);
    if (!Array.isArray(res.json?.models) ||
        res.json.models.some(m => typeof m?.slug !== "string" || !m.slug.trim())) {
      return backendFailure(res, "model_catalog_invalid", "invalid model inventory");
    }
    return null;
  }

  function eligibleModels(catalog) {
    const categories = Array.isArray(catalog.categories) ? catalog.categories : [];
    const disabled = (Array.isArray(catalog.versions) ? catalog.versions : [])
      .filter(v => v && (v.disabled === true || v.enabled === false));
    return (Array.isArray(catalog.models) ? catalog.models : []).filter(m =>
      m && typeof m.slug === "string" && !(Array.isArray(m.tags) && m.tags.some(t => typeof t === "string" && t.toLowerCase() === "hidden")) &&
      !categories.some(c => c?.disabled_by_admin === true &&
        (c.default_model === m.slug || Array.isArray(c.supported_models) && c.supported_models.includes(m.slug))) &&
      !disabled.some(v => Array.isArray(v.slugs) && v.slugs.includes(m.slug) || Array.isArray(v.intelligence_presets) && v.intelligence_presets.some(p => p?.model_slug === m.slug)));
  }

  function modelFamily(slug) {
    return slug?.replace(/-(instant|thinking)$/, "").replace(/-t-mini$/, "-mini");
  }

  function provenVariantLane(slug) {
    return typeof slug !== "string" ? null : slug.endsWith("-instant") ? "instant" :
      slug.endsWith("-thinking") || slug.endsWith("-t-mini") ? "thinking" : null;
  }

  // Keep the native picker selection as a model/lane/effort tuple. Model
  // defaults are preferences, not evidence that an effort is available.
  function pickerSelection(catalog, models, {family, lane, effort, latest = false, utility = false}) {
    const versions = (Array.isArray(catalog.versions) ? catalog.versions : [])
      .filter(v => v && v.disabled !== true && v.enabled !== false &&
        (!latest || v.picker_group !== "older") && Array.isArray(v.intelligence_presets) &&
        v.intelligence_presets.some(Boolean));
    const candidates = p => {
      const m = models.get(p?.model_slug);
      return m && (p.lane === lane || lane === "thinking" && family?.endsWith("-mini") && p.lane === "thinking_mini") &&
        (!family || modelFamily(m.slug) === family) &&
        (lane === "instant" ? m.reasoning_type !== "auto" && m.reasoning_type !== "reasoning" &&
          m.reasoning_type !== "pro" && (m.slug.endsWith("-instant") || !utility && m.slug.endsWith("-mini")) :
          !["none", "auto", "pro"].includes(m.reasoning_type));
    };
    // Native order, not a guessed numeric/lexical version rank.
    const version = latest ? versions[0] : versions.find(v => v.intelligence_presets.some(candidates));
    if (!version) return null;
    const presets = version.intelligence_presets.filter(candidates);
    const available = p => p.preset_type == null || p.preset_type === "available";
    const blocked = (slug, e) => presets.some(p => p.model_slug === slug &&
      (p.thinking_effort ?? null) === e && !available(p));
    const choices = presets.filter(available).flatMap(p => {
      const m = models.get(p.model_slug);
      const e = p.thinking_effort ?? null;
      if (blocked(m.slug, e) || (e !== null && !["standard","extended","min","max","ultra","xhigh","zero"].includes(e))) return [];
      if (lane === "instant") return e == null || e === "zero" ? [{model:m.slug, effort:null}] : [];
      if (e === "zero") return [];
      if (effort != null) {
        // An explicit preset effort, or a native configurable effort on an
        // effort-omitting preset, must be positively supported.
        const configurable = e == null && m.configurable_thinking_effort === true &&
          m.thinking_efforts?.some?.(v => v?.thinking_effort === effort);
        return (e === effort || configurable) && !blocked(m.slug, effort) ?
          [{model:m.slug, effort}] : [];
      }
      if (e == null && blocked(m.slug, m.default_thinking_effort ?? null)) return [];
      return [{model:m.slug, effort:e}];
    });
    if (new Set(choices.map(c => c.model)).size !== 1) return null;
    return choices.find(c => c.effort === (models.get(c.model).default_thinking_effort ?? null)) || choices[0];
  }

  const WIRE_TO_CODEX_EFFORT = {
    zero: "none", min: "low", standard: "medium",
    extended: "high", xhigh: "xhigh", max: "max", ultra: "max",
  };
  const CODEX_PICKER_PROBES = [
    ["none", "instant", "zero"],
    ["low", "thinking", "min"],
    ["medium", "thinking", "standard"],
    ["high", "thinking", "extended"],
    ["xhigh", "thinking", "xhigh"],
    ["max", "thinking", "max"],
  ];

  // Derive the exact Codex effort choices accepted by selectModel/pickerSelection
  // so Codex /model never advertises efforts that fail closed at dispatch.
  function pickerCatalogCapabilities(catalog, eligible, slug) {
    const versions = Array.isArray(catalog.versions) ? catalog.versions : [];
    const family = modelFamily(slug);
    const variants = (Array.isArray(catalog.models) ? catalog.models : [])
      .filter(m => typeof m?.slug === "string" && m.slug !== family && modelFamily(m.slug) === family);
    if (versions.length > 0 && variants.length > 0) {
      const supported = CODEX_PICKER_PROBES
        .filter(([, lane, wire]) => Boolean(pickerSelection(catalog, eligible, { family, lane, effort: wire })))
        .map(([codex]) => codex);
      const defChoice = pickerSelection(catalog, eligible, { family, lane: "thinking" }) ||
        pickerSelection(catalog, eligible, { family, lane: "instant" });
      const defWire = defChoice?.effort ?? (defChoice ? eligible.get(defChoice.model)?.default_thinking_effort : null);
      const defCodex = (defWire && WIRE_TO_CODEX_EFFORT[defWire]) ||
        (defChoice?.model?.endsWith("-instant") ? "none" : null);
      return {
        supported_efforts: supported,
        default_effort: defCodex && supported.includes(defCodex)
          ? defCodex
          : (supported.find(e => e !== "none") ?? supported[0] ?? null),
      };
    }
    const entry = eligible.get(slug);
    if (entry?.configurable_thinking_effort === true && Array.isArray(entry.thinking_efforts)) {
      const supported = [...new Set(entry.thinking_efforts
        .map(v => WIRE_TO_CODEX_EFFORT[v?.thinking_effort])
        .filter(Boolean))];
      const defCodex = WIRE_TO_CODEX_EFFORT[entry.default_thinking_effort] || null;
      return {
        supported_efforts: supported,
        default_effort: defCodex && supported.includes(defCodex) ? defCodex : (supported[0] ?? null),
      };
    }
    return null;
  }

  // Explicit native choices and observed continuation intent need no picker
  // lookup. Bare slugs may instead be Core's synthetic family identifiers.
  async function selectModel(opts, prior, chatId, accountId, projectId, cancelled) {
    if (opts.model != null && (typeof opts.model !== "string" || !opts.model.trim())) return {error:"invalid_model",detail:"explicit model must be a nonempty string"};
    if (opts.reasoning_effort != null && (typeof opts.reasoning_effort !== "string" || !opts.reasoning_effort.trim())) return {error:"invalid_reasoning_effort",detail:"explicit effort must be a nonempty string"};
    const explicit = typeof opts.model === "string" && opts.model.trim() || null;
    let model = explicit || prior.model;
    let effort = typeof opts.reasoning_effort === "string" && opts.reasoning_effort.trim() || null;
    const normalized = normalizeThinkingEffort("", effort);
    if (!normalized.ok) return {error: "invalid_reasoning_effort", detail: normalized.detail};
    const unavailable = detail => ({error: "model_selection_unavailable", detail});
    if (!model && chatId) return unavailable("existing conversation has no verified selected model");
    const isVirtualFamily = slug => Boolean(slug && !/-(instant|thinking|t-mini|pro|wm)$|^(auto|research)$/.test(slug));
    const lane = normalized.wire === "zero" ? "instant" : "thinking";
    const priorLane = provenVariantLane(prior.model), priorFamily = priorLane && modelFamily(prior.model);
    const family = isVirtualFamily(explicit);
    const sameFamily = Boolean(priorLane && (explicit ? family && explicit === priorFamily : chatId));
    const laneSwitch = Boolean(sameFamily && effort && lane !== priorLane);
    if (!opts.utility) {
      if (sameFamily && (!effort || !laneSwitch)) {
        return {model: prior.model, effort: effort ?? (prior.model === "auto" ? null : prior.effort)};
      }
      if (!effort && model === prior.model && model !== "auto") effort = prior.effort;
      if (model && !laneSwitch && !(family && model === explicit) && !(chatId && !explicit && effort && isVirtualFamily(prior.model))) {
        return {model, effort};
      }
    }
    if (laneSwitch) model = priorFamily;
    const result = await apiFetch(modelPath(Boolean(projectId)), accountScope(accountId), undefined, undefined, cancelled);
    const failure = modelCatalogFailure(result);
    if (failure) return failure;
    const catalog = result.json;
    const models = new Map(eligibleModels(catalog).map(m => [m.slug, m]));
    const choose = args => pickerSelection(catalog, models, args);
    if (opts.utility) {
      const preferred = explicit && choose({family:modelFamily(explicit), lane:"instant", utility:true});
      return preferred || choose({lane:"instant", latest:true, utility:true}) ||
        unavailable("no eligible utility instant model");
    }
    if (!model) return choose({lane, effort:normalized.wire, latest:true}) ||
      unavailable("no eligible latest native picker selection");
    // A bare native slug that is not a synthesized family remains explicit.
    // The same canonicalization as the Core catalog identifies actual aliases.
    const variants = (Array.isArray(catalog.models) ? catalog.models : [])
      .filter(m => typeof m?.slug === "string" && m.slug !== model && modelFamily(m.slug) === model);
    if (!laneSwitch && !variants.length && models.has(model)) return {model, effort};
    const instantOnly = !effort && variants.length > 0 &&
      variants.every(m => m.slug.endsWith("-instant"));
    return choose({family:model, lane:instantOnly ? "instant" : lane, effort:normalized.wire}) ||
      unavailable("requested family/effort has no eligible native picker selection");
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

  // Native public eligibility is independent of completion and content kind.
  // Use the same exclusions before terminal, history, answer or progress projection.
  function isPublicMessage(msg) {
    if (!msg || msg.metadata?.is_visually_hidden_from_conversation ||
        msg.metadata?.is_visually_hidden_reasoning_group || msg.metadata?.summary_type === "raw_cot") return false;
    if (msg.metadata?.clientOnlyMessage != null ||
        (msg.metadata && Object.hasOwn(msg.metadata, "post_response_feedback"))) return false;
    if (msg.author?.role !== "assistant") return true;
    // Native uk hides exact bare skip_completion on any assistant text;
    // native u additionally recognizes skip_notification on final/default text.
    if (msg.content?.content_type === "text") {
      const text = (typeof msg.content.text === "string" ? msg.content.text :
        (Array.isArray(msg.content.parts) ? msg.content.parts.filter(p => typeof p === "string").join("") : "")).trim();
      if (/^::\s*SKIP_COMPLETION\s*::$/.test(text)) return false;
      if ((msg.channel == null || msg.channel === "final") && (msg.recipient ?? "all") === "all") {
        if (text === "skip_notification") return false;
        if (text.startsWith("{") && text.endsWith("}") && text.length <= MAX_FINAL_BYTES) {
          try {
            const marker = JSON.parse(text);
            if (marker?.type === "skip_notification" && !Object.hasOwn(marker, "reason")) return false;
          } catch { /* Ordinary text, not a native skip control. */ }
        }
      }
    }
    return true;
  }

  function isVisibleAssistantMessage(msg) {
    return msg?.author?.role === "assistant" && (msg.recipient ?? "all") === "all" && isPublicMessage(msg);
  }

  function canExposeReasoning(msg) {
    return ["assistant", "tool"].includes(msg?.author?.role) && (msg.recipient ?? "all") === "all" &&
      isPublicMessage(msg) && msg.metadata?.reasoning_recap_type !== "hide_all";
  }

  function formatThoughtEntry(thought) {
    if (!thought || typeof thought !== "object") return "";
    const heading = typeof thought.summary === "string" ? thought.summary.trim() : "";
    let body = "";
    if (typeof thought.content === "string" && thought.content.trim()) {
      body = thought.content.trim();
    } else if (Array.isArray(thought.chunks)) {
      body = thought.chunks
        .map((c) => (typeof c === "string" ? c : typeof c?.text === "string" ? c.text : ""))
        .join("")
        .trim();
    }
    if (heading && body) {
      if (body === heading) return heading;
      if (body.startsWith(heading)) {
        const rest = body.slice(heading.length).trim();
        return rest ? `**${heading}**\n${rest}` : heading;
      }
      return `**${heading}**\n${body}`;
    }
    return body || heading;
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

  function isCommentaryMessage(msg) {
    return msg.channel === "commentary" || msg.metadata?.is_thinking_preamble_message === true ||
      msg.status === "finished_partial_completion" || (msg.status === "finished_successfully" && msg.end_turn === false);
  }

  function publicAnswerText(msg) {
    if (!isVisibleAssistantMessage(msg) || (msg.channel != null && msg.channel !== "final") ||
        isCommentaryMessage(msg) || !["text", "multimodal_text"].includes(msg.content?.content_type) || messageError(msg)) return null;
    const text = extractRawPartsText(msg);
    return text?.trim() ? text : null;
  }

  // Execution closure and public answer qualification are separate facts.
  function committedAnswerText(msg) {
    return incompleteMessage(msg) ? null : publicAnswerText(msg);
  }

  function extractTextFromMessage(msg) {
    if (!msg || typeof msg !== "object") return null;
    const role = msg.author && msg.author.role ? msg.author.role : "unknown";
    const contentType = msg.content && msg.content.content_type ? msg.content.content_type : "";
    if (contentType === "thoughts" || contentType === "reasoning_recap") return null;
    if (role === "assistant" && (msg.channel === "analysis" ||
      !isVisibleAssistantMessage(msg))) return null;
    const text = (extractRawPartsText(msg) || "").trim();
    if (!text) return null;
    return {
      id: msg.id || null,
      role,
      text: truncate(text),
      create_time: msg.create_time || null,
      model: (msg.metadata && msg.metadata.model_slug) || null,
      effort: (msg.metadata && (msg.metadata.reasoning_effort || msg.metadata.thinking_effort)) || null,
    };
  }

  function mappedNode(mapping, nodeId) {
    if (!mapping || typeof mapping !== "object" || Array.isArray(mapping) ||
        typeof nodeId !== "string" || !nodeId || !Object.hasOwn(mapping, nodeId)) return null;
    const node = mapping[nodeId];
    return node && typeof node === "object" && !Array.isArray(node) ? node : null;
  }

  // All history, ancestry and original-operation recovery use the same
  // bounded selected-branch walk. A partial walk is never terminal evidence.
  function selectedBranch(conv, ancestor = null) {
    const mapping = conv?.mapping;
    const nodes = [];
    const seen = new Set();
    const messageIds = new Set();
    let nodeId = conv?.current_node;
    while (typeof nodeId === "string" && nodeId && nodes.length < 4096 && !seen.has(nodeId)) {
      const node = mappedNode(mapping, nodeId);
      if (!node || (node.id != null && node.id !== nodeId)) break;
      seen.add(nodeId);
      if (node.message?.id) {
        if (messageIds.has(node.message.id)) break;
        messageIds.add(node.message.id);
      }
      nodes.push({ id: nodeId, message: node.message });
      if (node.parent === null) {
        const boundary = ancestor === null ? nodes.length - 1 : nodes.findIndex(n => n.id === ancestor);
        return { reached: boundary >= 0, nodes: (boundary >= 0 ? nodes.slice(0, boundary + 1) : nodes).reverse() };
      }
      nodeId = node.parent;
    }
    return { reached: false, nodes: nodes.reverse() };
  }

  function visibleBranchMessages(nodes) {
    return nodes.flatMap(({ id, message }) => {
      if (message?.metadata?.is_visually_hidden_from_conversation) return [];
      const extracted = extractTextFromMessage(message);
      return extracted && ["user", "assistant"].includes(extracted.role)
        ? [{ ...extracted, id: extracted.id || id }] : [];
    });
  }

  function extractLinearMessages(conv) {
    return visibleBranchMessages(selectedBranch(conv).nodes);
  }

  function isPublicUser(msg) {
    return msg?.author?.role === "user" && msg.metadata?.is_visually_hidden_from_conversation !== true;
  }

  function messageError(msg) {
    return msg?.metadata?.is_error === true || (msg?.author?.role === "assistant" &&
      (["error", "system_error"].includes(msg.content?.content_type) ||
        msg.metadata?.reasoning_status === "reasoning_cancelled"));
  }

  function terminalMessage(msg) {
    if (msg?.end_turn !== true || !isVisibleAssistantMessage(msg) ||
        ["thoughts", "reasoning_recap"].includes(msg.content?.content_type) || messageError(msg) ||
        (msg.channel != null && msg.channel !== "final")) return null;
    const finish = msg.metadata?.finish_details;
    // Only an explicit final can prove client stop; native recovery allows
    // absent channel for successful completion, not for unsuccessful ends.
    if (msg.channel === "final" && ["finished_successfully", "finished_partial_completion"].includes(msg.status) &&
        finish?.type === "interrupted" && finish.reason === "client_stopped") return "stopped";
    if (incompleteMessage(msg)) return null;
    return "settled";
  }

  function incompleteMessage(msg) {
    return messageError(msg) ||
      (msg?.author?.role === "assistant"
        ? msg.status !== "finished_successfully" || msg.metadata?.finish_details?.type === "interrupted"
        : ["in_progress", "finished_partial_completion"].includes(msg?.status));
  }

  // Strict selected-graph proof for unresolved original operations.
  function completionEvidence(msg) {
    // A completed tool's error result is not an unfinished remote turn.
    // Native recovery can accept a later explicit terminal after this item.
    const toolError = msg?.author?.role === "tool" && msg.status === "finished_successfully" &&
      msg.metadata?.is_error === true && msg.end_turn !== true &&
      msg.metadata?.finish_details?.type !== "interrupted";
    return { terminal: terminalMessage(msg),
      incomplete: toolError ? "completed_tool_error" : incompleteMessage(msg) ? "unresolved" : null,
      hidden: !msg || msg.metadata?.is_visually_hidden_from_conversation === true,
      assistant: msg?.author?.role === "assistant", publicUser: isPublicUser(msg) };
  }

  function consistentCompletion(evidence) {
    let lastTerminal = -1, terminalStates = new Set();
    for (let i = 0; i < evidence.length; i++) {
      if (evidence[i].terminal) {
        lastTerminal = i;
        terminalStates.add(evidence[i].terminal);
      }
    }
    if (terminalStates.size > 1) return { ok: false, reason: "contradictory_terminal" };
    if (lastTerminal >= 0) {
      for (let i = lastTerminal + 1; i < evidence.length; i++) {
        if (!evidence[i].hidden || evidence[i].incomplete) return { ok: false, reason: "post_terminal" };
      }
      return { ok: true, state: evidence[lastTerminal].terminal, index: lastTerminal };
    }
    let hasToolError = false, hasUnresolved = false;
    for (let i = 0; i < evidence.length; i++) {
      const e = evidence[i];
      if (e.incomplete === "completed_tool_error") hasToolError = true;
      else if (e.incomplete) hasUnresolved = true;
    }
    if (hasUnresolved) return { ok: false, reason: "incomplete_node" };
    if (hasToolError) return { ok: false, reason: "unterminated_tool_error" };
    return { ok: false, reason: evidence.some(e => e.assistant) ? "missing_terminal" : "no_assistant" };
  }

  // Compatibility text for public answer projections, with the existing UTF-8 bound.
  function boundedAnswerText(parts) {
    const text = parts.join("\n\n");
    return new TextEncoder().encode(text).byteLength <= MAX_FINAL_BYTES ? text : null;
  }

  function segmentOutcome(nodes) {
    const proof = consistentCompletion(nodes.map(n => completionEvidence(n.message)));
    if (!proof.ok) return null;
    const { state, index } = proof;
    const terminal = nodes[index];
    const text = state === "settled" ? boundedAnswerText(nodes.slice(0, index + 1)
      .map(n => committedAnswerText(n.message)).filter(text => text !== null)) : "";
    return { state, terminal, text: text ?? "" };
  }

  function selectedOriginal(conv, origin, { allowPrunedParent = false } = {}) {
    if (!origin?.user_message_id || !origin.parent_message_id) return null;
    const fresh = origin.fresh_chat === true;
    const parentInGraph = Object.hasOwn(conv?.mapping ?? {}, origin.parent_message_id);
    const replacedRoot = fresh && !parentInGraph;
    const prunedParent = allowPrunedParent && !fresh && !parentInGraph;
    // When parent_message_id exists in the graph, require it on the selected
    // branch (strict sibling-branch fencing). Only fresh server root replacement
    // or a settled continuation whose transient hidden parent was pruned may
    // anchor directly on our globally unique user_message_id.
    const branch = selectedBranch(conv, (replacedRoot || prunedParent) ? null : origin.parent_message_id);
    if (!branch.reached || (replacedRoot && branch.nodes[0].message != null)) return null;
    const index = branch.nodes.findIndex(n => n.message?.id === origin.user_message_id && isPublicUser(n.message));
    if (index < 1 || incompleteMessage(branch.nodes[index].message)) return null;
    if (prunedParent && !branch.nodes.slice(1, index).some(n => isPublicUser(n.message))) return null;
    if (!prunedParent && branch.nodes.slice(1, index).some(({ message }) => {
      if (incompleteMessage(message)) return true;
      const role = message?.author?.role;
      const hidden = message?.metadata?.is_visually_hidden_from_conversation === true;
      if (!replacedRoot) {
        if (["user", "developer"].includes(role)) return false;
        return !(allowPrunedParent && !fresh && role === "system" && hidden && message.channel == null && message.end_turn !== true);
      }
      if (["user", "developer"].includes(role)) return !hidden || isPublicUser(message);
      return role !== "system" || !hidden || message.channel != null || message.end_turn === true;
    })) return null;
    const remaining = branch.nodes.slice(index + 1);
    const nextUser = remaining.findIndex(n => isPublicUser(n.message));
    const segment = nextUser < 0 ? remaining : remaining.slice(0, nextUser);
    return { segment, later: nextUser < 0 ? [] : remaining.slice(nextUser),
      remote_head: nextUser < 0 ? conv.current_node : null };
  }

  function originalSegment(conv, origin, options) {
    const original = selectedOriginal(conv, origin, options);
    const proof = original && segmentOutcome(original.segment);
    return proof && { ...proof, later: original.later, remote_head: original.remote_head };
  }

  function laterTurnsComplete(nodes) {
    // A previously proved head may be followed by hidden bookkeeping
    // before the next public user. Never mistake it for a new turn.
    let start = nodes.findIndex(n => isPublicUser(n.message));
    if (start < 0) start = nodes.length;
    if (nodes.slice(0, start).some(n => n.message &&
        (!n.message.metadata?.is_visually_hidden_from_conversation || incompleteMessage(n.message)))) return false;
    for (let i = start + 1; i <= nodes.length; i++) {
      if (i === nodes.length || isPublicUser(nodes[i].message)) {
        if (!segmentOutcome(nodes.slice(start + 1, i))) return false;
        start = i;
      }
    }
    return true;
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
    if (!msg || typeof msg !== "object" ||
        msg.metadata?.is_visually_hidden_from_conversation ||
        msg.metadata?.is_visually_hidden_reasoning_group ||
        msg.metadata?.summary_type === "raw_cot" ||
        msg.metadata?.clientOnlyMessage != null ||
        (msg.metadata && Object.hasOwn(msg.metadata, "post_response_feedback"))) return null;
    const role = msg.author?.role;
    const sdk = msg.metadata?.chatgpt_sdk;
    const trm = msg.metadata?.tool_response_metadata;
    // Native connector envelopes can omit both SDK metadata and a public
    // tool name. Use their typed markers without exposing the payload.
    const connectorCode = msg.content?.content_type === "code" && msg.metadata;
    if (role === "assistant") {
      const recip = typeof msg.recipient === "string" ? msg.recipient.trim() : "";
      const isMcpRecip =
        Boolean(recip && recip !== "all") &&
        (Boolean(sdk) ||
          /termux|asdk_app_|connector|mcp/i.test(recip) ||
          recip.includes("/"));
      const nativeCall = connectorCode && Object.hasOwn(connectorCode, "connector_tool_payload");
      if (!isMcpRecip && !nativeCall) return null;
      const name = isMcpRecip ? formatMcpToolName(recip) : "MCP tool";
      return name ? `Running ${name}` : "";
    }
    if (role === "tool") {
      const nameRaw =
        (typeof msg.author?.name === "string" && msg.author.name.trim()) ||
        (typeof msg.recipient === "string" && msg.recipient !== "all" && msg.recipient.trim()) ||
        "";
      const isMcpTool =
        Boolean(sdk || trm?.mcp_tool_result || trm?.call_tool_result) ||
        /termux|asdk_app_|connector|mcp/i.test(nameRaw);
      const nativeResult = connectorCode && Object.hasOwn(connectorCode, "invoked_plugin") &&
        Object.hasOwn(connectorCode, "invoked_resource");
      if (!isMcpTool && !nativeResult) return null;
      if (msg.status !== "finished_successfully") return "";
      const name = (isMcpTool && formatMcpToolName(nameRaw)) || "MCP tool";
      const failed = msg.is_error === true || messageError(msg) ||
        trm?.mcp_tool_result?.isError === true ||
        trm?.call_tool_result?.isError === true;
      return `${failed ? "Failed" : "Completed"} ${name}`;
    }
    return null;
  }

  async function status(opts = {}) {
    const loginReq = isLoginRequired();
    let authState = loginReq ? "login_required" : "loading";
    let account = null;
    let models = [];
    let backendError = null;
    let retryAfter = null;
    const reportFailure = failure => {
      backendError = `${failure.error}${failure.native_error_code ? " (" + failure.native_error_code + ")" : ""}: ${truncate(failure.detail || "", 200)}`;
      retryAfter = failure.retry_after || null;
    };

    const completionClient = await ensureCompletionClient();
    const completionReady = Boolean(completionClient);
    if (!loginReq) {
      const native = await nativeAccountIdentity();
      if ((opts.account_only || opts.catalog_only) && native) {
        authState = "authenticated";
        account = {id:native.userId, account_id:native.id, name:null, plan:null};
      } else {
        const me = await apiFetch("/me", native ? accountScope(native.id) : undefined);
        retryAfter = me.retry_after || null;
        if (me.ok && me.json) {
          authState = "authenticated";
          const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
          const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
          const verified = native || await resolveNativeAccount(null, me);
          if (verified.error) reportFailure(verified);
          account = {
            id: me.json.id || null,
            account_id: verified.id || null,
            name: me.json.name || null,
            plan: personalOrg?.title || null,
          };
        } else if (me.status === 401 || me.status === 403 || me.status === 432) {
          authState = "login_required";
        } else {
          // A failed remote metadata read cannot disprove independently
          // observed native authentication, nor supply remote account data.
          if (native && me.http_ok) {
            authState = "authenticated";
            account = {id:native.userId, account_id:native.id, name:null, plan:null};
          }
          reportFailure(backendFailure(me));
        }
      }

      if (!backendError && authState === "authenticated" && account?.account_id && !opts.account_only) {
        const mRes = await apiFetch(modelPath(false), accountScope(account.account_id));
        retryAfter = mRes.retry_after || retryAfter;
        const failure = modelCatalogFailure(mRes);
        if (failure) {
          reportFailure(failure);
        } else {
          const eligible = new Map(eligibleModels(mRes.json).map((m) => [m.slug, m]));
          models = mRes.json.models.map((m) => {
            const caps = pickerCatalogCapabilities(mRes.json, eligible, m.slug);
            return {
              slug: m.slug,
              title: m.title || m.slug,
              description:
                typeof m.description === "string" && m.description.trim()
                  ? m.description.trim()
                  : null,
              max_tokens:
                typeof m.max_tokens === "number" && m.max_tokens > 0
                  ? m.max_tokens
                  : null,
              tags: Array.isArray(m.tags)
                ? m.tags.filter((t) => typeof t === "string")
                : [],
              ...(caps ? {
                supported_efforts: caps.supported_efforts,
                ...(caps.default_effort ? { default_effort: caps.default_effort } : {}),
              } : {}),
            };
          });
        }
      }
    }

    const onboarding = isOnboardingVisible();
    const uiState =
      authState === "login_required"
        ? "login_required"
        : completionReady
          ? "ready"
          : onboarding
            ? "onboarding"
            : "loading";

    const liveTurns = [...activeTurns.values()].filter(t => !isTerminalTurn(t));
    const primaryTurn = liveTurns.length > 0 ? liveTurns[liveTurns.length - 1] : [...activeTurns.values()].at(-1);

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
      rate_limiter: { read: readBudget.status(), send: sendBudget.status() },
      transport_counts: { ...transportCounts },
      onboarding_visible: onboarding,
      account,
      active_chat_id: (primaryTurn && primaryTurn.chatId) || currentChatIdFromUrl(),
      generating: liveTurns.some(t => t.state === "in_progress"),
      active_turn_count: liveTurns.length,
      active_turns: liveTurns.map((t) => ({
        state: t.state,
        lane_id: t.laneId,
        chat_id: t.chatId,
        project_id: t.projectId,
        model: t.model,
        started_at: t.startedAt,
      })),
      models,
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

  function validAccountId(id) {
    return typeof id === "string" && id.length > 0 && id.length <= 128 &&
      id !== "." && id !== ".." && id !== "default" && !/[\s\x00-\x1f\x7f/\\?#]/.test(id);
  }

  // The renderer's named authenticated identity atoms are native state,
  // not /me results, membership order, or a Provider-owned identity cache.
  // The AppHost still guards the actual authenticated request against this pin.
  async function nativeAccountIdentity(cancelled) {
    if (!isElectronAppOrigin()) return null;
    try {
      const scope = cachedCompletionClient?.scope || findAppScope();
      if (typeof scope?.get !== "function") return null;
      if (!nativeAuthOwner) {
        const wpReq = await findWebpackRequire(cancelled);
        if (cancelled?.()) return null;
        const matches = Object.entries(wpReq?.m || {}).filter(([, factory]) => {
          if (typeof factory !== "function") return false;
          const source = Function.prototype.toString.call(factory);
          return /chatGptAuthenticatedAccountId\$\s*:\s*\(\)\s*=>/.test(source) &&
            /chatGptAuthenticatedUserId\$\s*:\s*\(\)\s*=>/.test(source);
        });
        if (matches.length !== 1) return null;
        const owner = wpReq(matches[0][0]);
        if (!owner?.chatGptAuthenticatedAccountId$ || !owner?.chatGptAuthenticatedUserId$) return null;
        nativeAuthOwner = owner;
      }
      const id = scope.get(nativeAuthOwner.chatGptAuthenticatedAccountId$);
      const userId = scope.get(nativeAuthOwner.chatGptAuthenticatedUserId$);
      return validAccountId(id) ? {id, userId: typeof userId === "string" ? userId : null} : null;
    } catch (_) {
      return null;
    }
  }

  async function resolveNativeAccount(expected = null, meResponse = null, memberships = null, operation, cancelled) {
    if (expected != null && !validAccountId(expected)) {
      return {error:"invalid_expected_account_id", detail:"invalid account pin"};
    }
    const native = meResponse ? null : await nativeAccountIdentity(cancelled);
    if (cancelled?.()) return backendFailure(cancelledRead());
    // An explicit pin is immutable. On the AppHost path every scoped REST
    // request and native prepare/send verifies it at the effect boundary.
    // No standalone /me is needed to authorize that exact same pin.
    if (native) {
      return expected && expected !== native.id ?
        {error:"pinned_account_mismatch", detail:"native ChatGPT account changed"} : native;
    }
    if (expected && isElectronAppOrigin()) return {id:expected};
    const me = meResponse ?? await apiFetch("/me", undefined, undefined, operation, cancelled);
    if (cancelled?.()) return backendFailure(cancelledRead());
    if (!me.ok || !me.json) return backendFailure(me);
    const orgs = Array.isArray(me.json.orgs?.data) ? me.json.orgs.data : [];
    const userId = typeof me.json.id === "string" && me.json.id.trim() ? me.json.id : null;
    let id = me.json.account_id ?? (orgs.length === 1 ? orgs[0]?.id : null);
    const detail = "native ChatGPT account identity could not be verified";
    if (id == null && userId) {
      const resolved = await verifiedNativeAccountForUser(userId, memberships, operation, cancelled);
      if (cancelled?.()) return backendFailure(cancelledRead());
      if (resolved.error) return resolved;
      id = resolved.id;
      // A valid display-only /me cannot supply a header for ambiguity.
      if (!validAccountId(id)) return {error:"pinned_account_unavailable", detail};
    } else if (!validAccountId(id)) {
      return backendFailure(me, "pinned_account_unavailable", detail);
    }
    if (expected && expected !== id) return {error:"pinned_account_mismatch", detail};
    return {id, userId};
  }

  function accountScope(id) {
    return { headers: { "X-OpenAI-Expected-Account-Id": id } };
  }

  async function readChat(opts = {}) {
    const tracked = findTrackedTurn({ laneId: opts.lane_id, chatId: opts.chat_id });
    const chatId = opts.chat_id || (tracked && tracked.chatId) || currentChatIdFromUrl();
    if (!chatId) {
      return { state: "error", error: "chat_id_required", detail: "no chat_id provided or active" };
    }
    const account = opts.verify_account || opts.expected_account_id != null ? await resolveNativeAccount(opts.expected_account_id ?? null) : null;
    if (account && !account.id) return { ...account, state: "error" };
    const accountId = account?.id || null;
    const res = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, accountId ? accountScope(accountId) : undefined);
    if (!res.ok || !res.json) return backendFailure(res);
    if (opts.binding_only === true) {
      // The conditional binding write needs identity, never message history.
      // Retain the existing authenticated read and transport response cap.
      const graph = res.json, current = graph.current_node;
      const head = mappedNode(graph.mapping, current);
      if (!head || (head.id != null && head.id !== current) ||
          (graph.conversation_id != null && graph.conversation_id !== chatId)) {
        return backendFailure(res, "remote_head_unavailable", null);
      }
      return {state:"ok", chat_id:chatId, account_id:accountId,
        gizmo_id:graph.gizmo_id || null, current_node:current};
    }
    let messages = extractLinearMessages(res.json);
    const userTurnCount = messages.filter((message) => message.role === "user").length;
    const limit = Math.max(1, Math.min(200, Number(opts.limit) || 50));
    if (messages.length > limit) {
      messages = messages.slice(messages.length - limit);
    }
    const lastAssistant = [...messages].reverse().find((m) => m.role === "assistant") || null;
    return {
      state: "ok",
      chat_id: chatId,
      account_id: accountId,
      title: res.json.title || "",
      gizmo_id: res.json.gizmo_id || null,
      current_node: res.json.current_node || null,
      user_turn_count: userTurnCount,
      ...(lastAssistant?.model ? { last_model: lastAssistant.model } : {}),
      ...(lastAssistant?.effort ? { last_effort: lastAssistant.effort } : {}),
      ...(tracked?.chatId === chatId && tracked.error ? { local_turn_error: tracked.error.code } : {}),
      messages,
    };
  }

  async function renameChat(opts = {}) {
    const { chat_id, title } = opts;
    if (!chat_id || !title) {
      return { state: "error", error: "invalid_arguments", detail: "chat_id and title are required" };
    }
    const res = await apiFetch(`/conversation/${encodeURIComponent(chat_id)}`, {
      method: "PATCH",
      body: JSON.stringify({ title }),
    });
    if (!res.ok) {
      return backendFailure(res);
    }
    return { state: "ok", chat_id, title };
  }

  // Match Control is_safe_control_id: UTF-8 bytes, Unicode whitespace/control,
  // and path delimiters, not a guessed native project prefix.
  function validProjectId(id) {
    return typeof id === "string" && id.length > 0 && id !== "." && id !== ".." &&
      new TextEncoder().encode(id).length <= 128 && !/[\p{Cc}\p{White_Space}\p{Cs}\/\\?#]/u.test(id);
  }

  async function projectOperation(run, opts, expiresAt, creates = false) {
    const remaining = Number.isSafeInteger(expiresAt) ? Math.max(0, expiresAt - Date.now()) : 0;
    const deadline = monotonicNow() + remaining;
    const controller = new AbortController();
    const expire = () => controller.abort();
    const cancelled = () => {
      if (monotonicNow() >= deadline || Date.now() >= expiresAt) expire();
      return controller.signal.aborted;
    };
    const operation = {
      deadline, controller, cancelled, phase:"account",
      expired: new Promise(resolve => controller.signal.addEventListener("abort", resolve, {once:true})),
      check() {
        if (cancelled()) throw fetchTimeout("project_deadline_exceeded");
      },
      dispatch() {
        this.check();
        if (this.phase === "pre_create") this.phase = "create";
      },
    };
    const timer = setTimeout(expire, remaining);
    let result;
    try {
      operation.check();
      result = await Promise.race([
        run(opts, operation),
        operation.expired.then(() => { throw fetchTimeout("project_deadline_exceeded"); }),
      ]);
      operation.check();
    } catch (_) {
      result = cancelled() ? backendFailure(projectTimeout(operation)) :
        { state:"error", error:"project_operation_failed", detail:"AppHost project operation failed" };
    } finally {
      clearTimeout(timer);
    }
    if (result.state !== "error") return result;
    return { ...result, phase: operation.phase, ...(creates ? {
      creation_outcome: result.creation_outcome ??
        (operation.phase === "create" ? "unknown" : "rejected"),
    } : {}) };
  }

  async function listProjects(opts, operation) {
    // AppHost sidebar accepts at most 50; the internal name resolver asks
    // for the maximum by omitting limit, while Control supplies its own default.
    const limit = Math.max(1, Math.min(50, Number(opts.limit) || 50));
    const account = await resolveNativeAccount(opts.expected_account_id ?? null, null, null, operation);
    if (!account.id) return { ...account, state: "error" };
    const cursor = opts.cursor ? `&cursor=${encodeURIComponent(opts.cursor)}` : "";
    operation.phase = "list";
    const res = await apiFetch(`/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=${limit}${cursor}`,
      accountScope(account.id), undefined, operation);
    if (!res.ok) return backendFailure(res, res.http_ok ? "project_list_invalid" : undefined);
    if (!res.json) return backendFailure(res);
    const items = res.json.items;
    const next = res.json.cursor;
    // Native sidebar uses the server limit and nullable cursor. Missing cursor
    // is accepted only on a short page; an oversized page cannot be truncated.
    if (!Array.isArray(items) || items.length > limit ||
        (next === undefined && items.length === limit) ||
        (next != null && (typeof next !== "string" || !next.trim()))) {
      return backendFailure(res, "project_list_invalid", "invalid or truncated project page");
    }
    const projects = [];
    for (const item of items) {
      const g = item?.gizmo?.gizmo || item?.gizmo || item;
      const name = g?.display?.name || g?.name;
      if (!validProjectId(g?.id) || typeof name !== "string" || !name.trim()) {
        return backendFailure(res, "project_list_invalid", "invalid project item");
      }
      projects.push({ id: g.id, name, updated_at: g.updated_at || null });
    }
    return { state: "ok", account_id: account.id, projects, next_cursor: next ?? null };
  }

  async function readProject(opts, operation) {
    const { project_id } = opts;
    if (!project_id) {
      return { state: "error", error: "project_id_required", detail: "project_id is required" };
    }
    const account = await resolveNativeAccount(opts.expected_account_id ?? null, null, null, operation);
    if (!account.id) return { ...account, state: "error" };
    const scope = accountScope(account.id);
    operation.phase = "read";
    const cursor = opts.cursor ? `&cursor=${encodeURIComponent(opts.cursor)}` : "";
    const res = await apiFetch(
      `/gizmos/${encodeURIComponent(project_id)}/conversations?limit=${Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT))}${cursor}`,
      scope, undefined, operation
    );
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    const items = Array.isArray(res.json.items) ? res.json.items : [];
    return {
      state: "ok",
      account_id: account.id,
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

  async function createProject(opts, operation) {
    const name = typeof opts.name === "string" ? opts.name.trim() : "";
    if (!name) {
      return { state: "error", error: "project_name_required", detail: "non-empty name required" };
    }
    const account = await resolveNativeAccount(opts.expected_account_id ?? null, null, null, operation);
    if (!account.id) return { ...account, state: "error" };
    const payload = {
      name,
      instructions: typeof opts.instructions === "string" ? opts.instructions : "",
      ...(typeof opts.memory_scope === "string" && opts.memory_scope.trim()
        ? { memory_scope: opts.memory_scope.trim() }
        : {}),
    };
    operation.phase = "pre_create";
    const res = await apiFetch("/projects", {
      ...accountScope(account.id), method: "POST", body: JSON.stringify(payload),
    }, undefined, operation);
    if (!res.ok || !res.json) {
      const failure = backendFailure(res, res.http_ok && !res.ok ? "project_create_unknown" : undefined);
      // No automatic replay of a possibly committed creation. A subsequent
      // get-or-create must first resolve the original name live.
      return { ...failure, creation_outcome: operation.phase === "create" &&
        (res.status === 0 || res.status >= 500 || res.http_ok) ? "unknown" : "rejected" };
    }
    const unknown = detail => ({...backendFailure(res, "project_create_unknown", detail), creation_outcome: "unknown"});
    const g =
      (res.json.resource && res.json.resource.gizmo) ||
      res.json.gizmo ||
      res.json.resource ||
      res.json;
    if (!validProjectId(g?.id)) {
      return unknown("project creation returned no valid identity");
    }
    // Native create trims its input and consumes resource.gizmo.id. A missing
    // name is not a contradiction, but any returned name must agree.
    if ([g.display?.name, g.name].some(n => n != null &&
        (typeof n !== "string" || n.trim() !== name))) {
      return unknown("project creation returned a contradictory name");
    }
    return {
      state: "ok",
      account_id: account.id,
      project_id: g.id,
      name,
      memory_scope: g.memory_scope || null,
      ...(res.retry_after ? {retry_after: res.retry_after} : {}),
    };
  }

  function isTerminalTurn(turn) {
    return ["rejected", "settled", "stopped", "failed"].includes(turn.state);
  }

  function turnSnapshot(turn) {
    const items = turn.state === "settled" ? Array.from(turn.items.values())
      .filter(item => item.committed && item.text)
      .map(({ id, kind, text }) => ({ id, kind, text })) : [];
    return {
      state: turn.state,
      lane_id: turn.laneId,
      chat_id: turn.chatId,
      account_id: turn.accountId,
      project_id: turn.projectId,
      selected_model: turn.model || null,
      selected_effort: turn.thinkingEffort || null,
      user_message_id: turn.admissionGranted || turn.state === "rejected" ? turn.userMessageId : null,
      parent_message_id: turn.admissionGranted || turn.state === "rejected" ? turn.parentMessageId : null,
      ...(turn.admissionGranted && turn.freshChat ? { fresh_chat: true } : {}),
      message_id: turn.messageId,
      ...(turn.remoteHead ? { remote_head: turn.remoteHead } : {}),
      generating: turn.state === "in_progress",
      ...(turn.state === "rejected" ? { executed: false } : {}),
      ...(turn.error ? { error: turn.error.code, detail: turn.error.detail,
        ...(turn.error.retry_after ? { retry_after: turn.error.retry_after } : {}) } : {}),
      ...(turn.usage ? { usage: turn.usage } : {}),
      ...(turn.state === "settled" && !items.some(item => item.kind === "answer")
        ? { output_unavailable: true } : {}),
      items,
      assistant_text: items.filter(item => item.kind === "answer").map(item => item.text).join("\n\n"),
      reasoning_summary: truncate(items.filter(item => item.kind === "reasoning_summary").map(item => item.text).join("\n\n")),
    };
  }

  async function readyGraph(chatId, accountId) {
    const scope = accountScope(accountId);
    const ss = await apiFetch(`/conversation/${encodeURIComponent(chatId)}/stream_status`, scope, 8000);
    if (!ss.ok || !ss.json || typeof ss.json.status !== "string") {
      return { ...backendFailure(ss), state: "unknown", chat_id: chatId };
    }
    const remote_stream_status = ss.json.status;
    if (remote_stream_status === "IS_STREAMING") {
      return { state: "busy", chat_id: chatId, generating: true, remote_stream_status };
    }
    if (!["COMPLETE", "IDLE", "NOT_STREAMING", "NONE"].includes(remote_stream_status)) {
      return { state: "unknown", error: "stream_status_unknown", chat_id: chatId, remote_stream_status };
    }
    const res = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, scope);
    if (!res.ok || !res.json) return { ...backendFailure(res), state: "unknown", chat_id: chatId };
    const current = res.json.current_node;
    const head = mappedNode(res.json.mapping, current);
    if (!head) return { ...backendFailure(res, "remote_head_unavailable", null), state: "unknown", chat_id: chatId };
    if (["in_progress", "finished_partial_completion"].includes(head.message?.status) &&
        !terminalMessage(head.message)) {
      return { state: "unknown", chat_id: chatId, error: "remote_head_unavailable" };
    }
    return { state: "ready", chat_id: chatId, remote_stream_status, graph: res.json };
  }

  async function observeChat(opts = {}) {
    const laneId = typeof opts.lane_id === "string" && opts.lane_id.trim() || null;
    const chatId = typeof opts.chat_id === "string" && opts.chat_id.trim() || null;
    if (laneId) {
      const turn = activeTurns.get(laneId);
      if (turn && chatId && turn.chatId !== chatId) {
        return { state: "unknown", lane_id: laneId, error: "dispatch_identity_changed" };
      }
      const local = turn ? turnSnapshot(turn) : null;
      const fields = ["chat_id", "account_id", "project_id", "user_message_id", "parent_message_id", "fresh_chat"];
      if (local && fields.some(key => opts[key] !== undefined && (key === "project_id" || opts[key] !== null) && opts[key] !== local[key])) {
        return { state: "unknown", lane_id: laneId, error: "dispatch_identity_changed" };
      }
      const controlAnchor = opts.control_user_message_id;
      const recovery = opts.account_id && Object.hasOwn(opts, "project_id") && opts.parent_message_id &&
        (opts.user_message_id || (controlAnchor && controlAnchor === local?.user_message_id));
      if (turn && (opts.local_only || isTerminalTurn(turn) || (turn.state === "in_progress" && !recovery))) return local;
      if (opts.local_only) return { state: "not_found", lane_id: laneId, chat_id: chatId };
      if (!local && controlAnchor && opts.user_message_id && opts.user_message_id !== controlAnchor) {
        return { state: "unknown", lane_id: laneId, error: "dispatch_identity_changed" };
      }
      const origin = local || { ...opts, user_message_id: controlAnchor || opts.user_message_id };
      if (!origin.chat_id || !origin.account_id || !origin.user_message_id || !origin.parent_message_id ||
          !Object.prototype.hasOwnProperty.call(origin, "project_id") || (turn && !turn.admissionGranted)) {
        return local || { state: "not_found", lane_id: laneId, chat_id: chatId };
      }
      const account = await resolveNativeAccount(origin.account_id);
      // Keep the original local snapshot intact, but replace its entire error
      // projection with the current observation, including absent fields.
      const { error: _error, detail: _detail, native_error_code: _nativeErrorCode,
        retry_after: _retryAfter, ...localSnapshot } = local || {};
      const unknown = (error, failure = {}) => ({ ...localSnapshot, state: "unknown", generating: false,
        lane_id: laneId, chat_id: origin.chat_id,
        error, ...(failure.detail != null ? {detail: failure.detail} : {}),
        ...(failure.native_error_code ? {native_error_code: failure.native_error_code} : {}),
        ...(failure.retry_after ? {retry_after: failure.retry_after} : {}) });
      const rd = account.id === origin.account_id && !(turn && isTerminalTurn(turn))
        ? await readyGraph(origin.chat_id, account.id) : null;
      if (activeTurns.has(laneId) && activeTurns.get(laneId) !== turn) {
        return unknown("dispatch_identity_changed");
      }
      if (turn && isTerminalTurn(turn)) return turnSnapshot(turn);
      if (!rd) return unknown(account.error || "pinned_account_mismatch", account);
      // An unrelated historical UNKNOWN is not evidence against this exact
      // original's idle graph proof. Keep actual reservations/operations,
      // pending stop effects and competing claims to the admitted user fenced.
      if ([...activeTurns.values()].some(t => t !== turn && t.chatId === origin.chat_id && !isTerminalTurn(t) &&
          (t.state === "in_progress" || t.stopRequest !== null ||
            (t.admissionGranted && t.userMessageId === origin.user_message_id)))) {
        return unknown("response_pending_unknown");
      }
      // A chat-level streaming status alone cannot identify a cold or lost turn.
      if (rd.state === "busy" && turn?.state === "in_progress") return turnSnapshot(turn);
      if (rd.state !== "ready" || (rd.graph.gizmo_id || null) !== (origin.project_id || null) ||
          (rd.graph.conversation_id && rd.graph.conversation_id !== origin.chat_id)) {
        return unknown(rd.error || "response_pending_unknown", rd);
      }
      const proof = originalSegment(rd.graph, origin);
      if (!proof) return unknown("response_pending_unknown");
      const messageId = proof.terminal.message.id;
      if (turn) {
        turn.items.clear();
        if (proof.text) turn.items.set("answer:recovered", { id: "answer:recovered", kind: "answer", text: proof.text, committed: true });
        turn.messageId = messageId;
        turn.remoteHead = proof.remote_head;
        turn.finish(proof.state);
        return turnSnapshot(turn);
      }
      return { state: proof.state, lane_id: laneId, chat_id: origin.chat_id,
        account_id: account.id, project_id: origin.project_id || null,
        user_message_id: origin.user_message_id, parent_message_id: origin.parent_message_id,
        ...(origin.fresh_chat === true ? { fresh_chat: true } : {}),
        remote_head: proof.remote_head, message_id: messageId,
        generating: false, assistant_text: proof.text, output_unavailable: !proof.text };
    }
    if (!chatId) return { state: "unknown", error: "chat_id_required" };
    const local = [...activeTurns.values()].filter(t => t.chatId === chatId && !isTerminalTurn(t));
    if (local.some(t => t.state === "in_progress")) return { state: "busy", chat_id: chatId, generating: true };
    if (local.length) return { state: "unknown", chat_id: chatId, error: "response_pending_unknown" };
    if (opts.local_only) return { state: "not_found", chat_id: chatId };
    const account = await resolveNativeAccount(opts.account_id ?? null);
    if (!account.id) return { ...account, state: "unknown", chat_id: chatId };
    const { graph, ...rd } = await readyGraph(chatId, account.id);
    if ([...activeTurns.values()].some(t => t.chatId === chatId && !isTerminalTurn(t))) {
      return { state: "unknown", chat_id: chatId, error: "response_pending_unknown" };
    }
    if (rd.state === "ready" && ((Object.hasOwn(opts, "project_id") && (graph.gizmo_id || null) !== opts.project_id) ||
        (graph.conversation_id && graph.conversation_id !== chatId))) {
      return { state: "unknown", chat_id: chatId, error: "dispatch_identity_changed" };
    }
    return rd.state === "ready" ? { ...rd, generating: false } : rd;
  }

  async function stopSingleTurn(turn, client) {
    if (activeTurns.get(turn.laneId) !== turn || isTerminalTurn(turn) ||
        turn.error?.code === "native_chat_changed" ||
        (turn.state !== "in_progress" && !(turn.admissionGranted && turn.stopRequest === "requested"))) return;
    if (!turn.dispatched) {
      turn.stopRequest = "requested";
      turn.startup.abort();
      turn.finish("rejected", { code: "chatgpt_generation_stopped", detail: "stopped before dispatch" });
      return;
    }
    if (turn.stopRequest === "in_flight" || turn.stopRequest === "accepted") return;
    turn.stopRequest = "requested";
    if (!turn.admissionGranted) {
      turn.startup.abort();
      return;
    }
    if (!client || !turn.requestId || !turn.chatId) return;
    turn.stopRequest = "in_flight";
    try {
      await client.stopCompletion(
        { conversation_id: turn.chatId },
        { conduitToken: turn.conduitToken || undefined }
      );
      if (activeTurns.get(turn.laneId) === turn && !isTerminalTurn(turn)) turn.stopRequest = "accepted";
    } catch (_) {
      // A thrown stop may still have taken effect. Retain the obligation;
      // explicit retry eligibility remains limited by the existing guard.
      if (activeTurns.get(turn.laneId) === turn && !isTerminalTurn(turn)) turn.stopRequest = "uncertain";
    }
    // The HTTP stop ACK is not a remote terminal event. Do not cancel the
    // native observation stream or suppress a racing normal completion.
  }

  async function stopGeneration(opts = {}) {
    const laneId = typeof opts.lane_id === "string" && opts.lane_id.trim() || null;
    const chatId = typeof opts.chat_id === "string" && opts.chat_id.trim() || null;
    if (opts.all === true && !laneId && !chatId) {
      const targets = generatingTurns();
      const client = await ensureCompletionClient();
      for (const turn of targets) await stopSingleTurn(turn, client);
      return { state: "ok", results: targets.map(turnSnapshot),
        remaining_active_count: generatingTurns().length };
    }
    if (!laneId && !chatId || opts.all === true) {
      return { state: "rejected", executed: false, error: "stop_target_required" };
    }
    const turn = laneId ? findTrackedTurn({ laneId, chatId })
      : generatingTurns().filter(t => t.chatId === chatId).length === 1
        ? generatingTurns().find(t => t.chatId === chatId) : null;
    if (!turn || (opts.admission_token && turn.admissionToken !== opts.admission_token) ||
        (opts.account_id && turn.accountId !== opts.account_id)) {
      return { state: "not_found", lane_id: laneId, chat_id: chatId };
    }
    await stopSingleTurn(turn, await ensureCompletionClient());
    return { ...turnSnapshot(turn), remaining_active_count: generatingTurns().length };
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

  async function sendMessage(opts = {}) {
    const candidate = opts.native_candidate || null;
    const prompt = typeof opts.prompt === "string" ? opts.prompt : "";
    const chatId = typeof opts.chat_id === "string" && opts.chat_id.trim() || null;
    const laneId = typeof opts.lane_id === "string" && opts.lane_id.trim() || newUuid();
    const admissionToken = opts.admission_token;
    let turn = null;
    const preErr = (obj) => {
      if (turn) {
        turn.finish("rejected", { code: obj.error || "dispatch_rejected", detail: obj.detail || "",
          retry_after: obj.retry_after });
        return { ...obj, ...turnSnapshot(turn) };
      }
      return { ...obj, state: "rejected", executed: false, lane_id: laneId, chat_id: chatId };
    };
    if (typeof admissionToken !== "string" || !admissionToken ||
        typeof globalThis.__termuxChatGptStream !== "function") {
      return preErr({ error: "dispatch_admission_unavailable", detail: "native admission route is required" });
    }
    if (isLoginRequired()) return preErr({ error: "login_required", detail: "ChatGPT account login required" });
    if (!candidate && !prompt.trim()) return preErr({ error: "prompt_required", detail: "non-empty prompt required" });

    const blockedLane = () => {
      const liveTurns = generatingTurns();
      if (activeTurns.has(laneId) && activeTurns.get(laneId).state !== "rejected") {
        return {
          state: "unknown",
          error: "original_lane_exists",
          detail: "lane already has a possibly submitted response",
          lane_id: laneId,
          chat_id: activeTurns.get(laneId).chatId || chatId,
        };
      }
      if (chatId) {
        const sameChat = [...activeTurns.values()].find(t => t.chatId === chatId && !isTerminalTurn(t));
        if (sameChat) {
          const active = sameChat.state === "in_progress";
          return preErr({
            error: active ? "generation_already_active" : "response_pending_unknown",
            detail: active ? "conversation already has an active response" :
              "conversation has an unresolved original response; observe the original operation before a successor",
            chat_id: chatId,
          });
        }
      }
      if (liveTurns.length >= MAX_CONCURRENT_GENERATING ||
          [...activeTurns.values()].filter(t => !isTerminalTurn(t)).length >= MAX_TRACKED_TURNS) {
        return preErr({
          state: "error",
          error: "too_many_active_generations",
          detail: `at most ${MAX_CONCURRENT_GENERATING} concurrent lanes are allowed`,
          active_turn_count: liveTurns.length,
        });
      }

      return null;
    };
    const initialBlock = blockedLane();
    if (initialBlock) return initialBlock;
    let resolveObservation, resolveTerminal, resolveAdmission;
    const observationPromise = new Promise(resolve => { resolveObservation = resolve; });
    const terminalPromise = new Promise(resolve => { resolveTerminal = resolve; });
    const admissionPromise = new Promise(resolve => { resolveAdmission = resolve; });
    turn = {
      dispatched: false,
      laneId, chatId, admissionToken, freshChat: chatId === null,
      startedAt: new Date().toISOString(),
      requestId: null, conduitToken: null,
      projectId: null, model: null, accountId: null,
      userMessageId: null, parentMessageId: null,
      state: "in_progress", stopRequest: null, error: null,
      startup: new AbortController(),
      admissionAck: null, admissionGranted: false,
      messageId: null,
      items: new Map(),
      finish: (state, error = null) => {
        if (isTerminalTurn(turn)) return;
        turn.state = state;
        turn.error = error;
        if (isTerminalTurn(turn)) resolveTerminal();
        resolveObservation();
      },
    };
    activeTurns.delete(laneId);
    activeTurns.set(laneId, turn);
    pruneSettledTurns();
    globalThis.__termuxChatGptStream(JSON.stringify({
      kind: "reserved", lane_id: laneId, token: admissionToken
    }));
    if (Date.now() < retryAfterUntil) {
      return preErr({
        state: "error",
        error: "backend_http_429",
        detail: "Retry-After cooldown",
        retry_after: String(remainingRetryAfterSecs()),
      });
    }

    const shouldWaitForBoot =
      isElectronAppOrigin() || Boolean(location && location.protocol === "about:");
    const cancelled = () => turn.startup.signal.aborted || isTerminalTurn(turn);
    const client = await ensureCompletionClient(shouldWaitForBoot ? 30000 : 0, cancelled);
    if (cancelled()) return turnSnapshot(turn);
    if (!client) {
      return preErr({
        state: "error",
        error: "completion_client_unavailable",
        detail: "in-app CompletionClient not initialized yet",
      });
    }

    const expectedAccountId = opts.expected_account_id ?? null;
    const resolved = await resolveNativeAccount(expectedAccountId, null, null, undefined, cancelled);
    if (cancelled()) return turnSnapshot(turn);
    if (!resolved.id) return preErr(resolved);
    const dispatchAccountId = resolved.id;

    let projectId =
      typeof opts.project_id === "string" && opts.project_id.trim() ? opts.project_id.trim() : null;
    let parentMessageId = candidate ? candidate.parent_message_id : newUuid();
    let missedRemoteSyncText = "";
    let syncedRemoteNode = null;
    let priorSelection = {};

    // Resolve the live server `current_node` on continuations so turns sent from
    // ChatGPT Web/Mobile App between Codex TUI turns are never forked/orphaned,
    // and surface any missed remote turns as a concise opening commentary block.
    if (chatId) {
      const expectedHead =
        typeof opts.expected_head === "string" && opts.expected_head.trim()
          ? opts.expected_head.trim()
          : null;
      const convRes = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, accountScope(dispatchAccountId), undefined, undefined, cancelled);
      if (cancelled()) return turnSnapshot(turn);
      if (!convRes.ok || !convRes.json) {
        return preErr(backendFailure(convRes));
      }
      const remoteNode =
        typeof convRes.json.current_node === "string" && convRes.json.current_node
          ? convRes.json.current_node
          : null;
      if (!remoteNode || (convRes.json.conversation_id && convRes.json.conversation_id !== chatId)) {
        return preErr({ ...backendFailure(convRes, "remote_head_unavailable",
          "target conversation current_node is missing"), chat_id: chatId });
      }
      const head = mappedNode(convRes.json.mapping, remoteNode);
      if (!head) {
        return preErr(backendFailure(convRes, "remote_head_unavailable", "selected conversation head is absent from its graph"));
      }
      const headMessage = head.message;
      if (["in_progress", "finished_partial_completion"].includes(headMessage?.status) && !terminalMessage(headMessage)) {
        return preErr({
          state: "error",
          error: "generation_already_active",
          detail: "target conversation currently has an active remote generation",
          chat_id: chatId,
        });
      }
      if (expectedHead && remoteNode !== expectedHead) {
        return preErr({
          state: "error",
          error: "expected_head_mismatch",
          detail: "conversation head changed since last read",
          current_node: remoteNode,
        });
      }
      if ((opts.strict_project || candidate || projectId) &&
          (convRes.json.gizmo_id || null) !== projectId) {
        return preErr({ state: "error", error: "pinned_project_mismatch", detail: "target conversation belongs to a different project" });
      }
      priorSelection = graphSelection(convRes.json);
      if (!candidate) {
        parentMessageId = remoteNode;
        if (!projectId && typeof convRes.json.gizmo_id === "string" && convRes.json.gizmo_id) {
          projectId = convRes.json.gizmo_id;
        }
      } else {
        let later;
        if (candidate.previous_origin && parentMessageId === candidate.previous_origin.user_message_id) {
          const original = selectedOriginal(convRes.json, candidate.previous_origin, { allowPrunedParent: true });
          if (!original) {
            return preErr({ error: "native_reconciliation_required", detail: "committed original anchor is not on the selected branch" });
          }
          later = original.later;
        } else {
          const branch = selectedBranch(convRes.json, parentMessageId);
          if (!branch.reached) {
            return preErr({
              error: "stale_conversation_branch",
              detail: "pinned parent node is not an ancestor of current conversation head",
              current_node: remoteNode,
            });
          }
          later = branch.nodes.slice(1);
        }
        if (!laterTurnsComplete(later)) {
          return preErr({ error: "native_reconciliation_required", detail: "subsequent remote branch is not confirmed" });
        }
        const missed = visibleBranchMessages(later);
        if (missed.length) {
          missedRemoteSyncText = formatMissedRemoteTurnsCommentary(missed);
          syncedRemoteNode = remoteNode;
        }
        parentMessageId = remoteNode;
      }
    }

    const selection = await selectModel(opts, priorSelection, chatId, dispatchAccountId, projectId, cancelled);
    if (cancelled()) return turnSnapshot(turn);
    if (selection.error) return preErr(selection);
    const {model: modelSlug, effort: rawEffort} = selection;
    const normalizedEffort = normalizeThinkingEffort(modelSlug, rawEffort);
    if (!normalizedEffort.ok) {
      return preErr({
        state: "error",
        error: "invalid_reasoning_effort",
        detail: normalizedEffort.detail,
      });
    }
    const thinkingEffort = normalizedEffort.wire;
    const isTemporary = opts.temporary === true;

    if (isTemporary) projectId = null;
    const userMsgId = opts.user_message_id || newUuid();
    const wireMessages = candidate ? buildStructuredWireMessages(candidate) : null;
    if (candidate && !wireMessages) {
      return preErr({
        state: "error",
        error: "native_input_unsupported",
        detail: "invalid structured message payload",
      });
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

    if (isTerminalTurn(turn)) return turnSnapshot(turn);
    Object.assign(turn, {
      accountId: dispatchAccountId, projectId, model: modelSlug, thinkingEffort, parentMessageId,
      userMessageId: candidate
        ? [...wireMessages].reverse().find(m => m.author?.role === "user" && !m.metadata?.is_visually_hidden_from_conversation)?.id
        : userMsgId,
    });
    if (!turn.userMessageId) return preErr({ error: "native_user_input_required", detail: "genuine user anchor required" });

    const emitIdentity = event => globalThis.__termuxChatGptStream(JSON.stringify({
      lane_id: laneId, token: admissionToken, ...event,
    }));
    let gateInvoked = false;
    const beforeFirstDispatch = () => {
      if (gateInvoked || isTerminalTurn(turn)) {
        throw new Error("native initial dispatch gate is closed");
      }
      gateInvoked = true;
      if (turn.startup.signal.aborted) {
        turn.finish("rejected", { code: "chatgpt_generation_stopped", detail: "stopped before native admission" });
        throw turn.startup.signal.reason;
      }
      if (Date.now() < retryAfterUntil) {
        turn.finish("rejected", {code:"backend_http_429", detail:"Retry-After cooldown",
          retry_after:String(remainingRetryAfterSecs())});
        throw new Error("Retry-After cooldown");
      }
      return new Promise((resolve, reject) => {
        const cleanup = () => {
          clearTimeout(timer);
          turn.startup.signal.removeEventListener("abort", abort);
          turn.admissionAck = null;
        };
        const refuse = (code, detail, retry_after) => {
          cleanup();
          turn.finish("rejected", { code, detail, retry_after });
          reject(new Error(detail));
          return false;
        };
        const abort = () => refuse("chatgpt_generation_stopped", "stopped before native admission");
        const timer = setTimeout(() => refuse("dispatch_admission_timeout", "native admission timed out before ACK"), 15000);
        turn.startup.signal.addEventListener("abort", abort, { once: true });
        turn.admissionAck = () => {
          if (Date.now() < retryAfterUntil) {
            return refuse("backend_http_429", "Retry-After cooldown", String(remainingRetryAfterSecs()));
          }
          cleanup();
          turn.admissionGranted = true;
          resolveAdmission();
          resolve();
          if (!chatId && turn.chatId) emitIdentity({ kind: "conversation_identity", chat_id: turn.chatId });
          return true;
        };
        emitIdentity({ kind: "admission", identity: {
          account_id: dispatchAccountId, project_id: projectId, chat_id: chatId,
          user_message_id: turn.userMessageId, parent_message_id: parentMessageId,
        } });
      });
    };

    const emitStream = opts.push_events === true && typeof globalThis.__termuxChatGptStream === "function"
      ? (payload) => globalThis.__termuxChatGptStream(JSON.stringify({ lane_id: laneId, ...payload }))
      : () => {};

    let lastActivity = 0;
    const activity = () => {
      if (isTerminalTurn(turn)) return;
      const now = Date.now();
      if (now - lastActivity >= 1000) {
        lastActivity = now;
        emitStream({ kind: "activity" });
      }
    };

    const preserveText = opts.preserve_text === true;
    const submittedInputs = new Map(requestPayload.messages.map(msg => [msg.id, {
      role: msg.author?.role, publicUser: isPublicUser(msg),
    }]));
    let scopeConflict = null;
    let nativeStop = null, terminalConflict = false, adverseOutcome = false, ambiguousStop = false;
    let terminalId = null;
    const publishable = item => !["answer", "partial_answer"].includes(item.kind) ||
      (!preserveText && new TextEncoder().encode(item.text).byteLength <= MAX_FINAL_BYTES);
    const publishItem = (item, order, old) => {
      if (!publishable(item)) {
        // Withdraw an obsolete local live projection, not the Native source.
        if (old && publishable(old)) emitStream({ kind: "item_remove", item_id: item.id });
        return;
      }
      emitStream({ kind: "item_upsert", item_id: item.id, item_kind: item.kind,
        text: item.text, committed: item.committed, streamable: item.streamable, order });
    };
    const removeItem = id => {
      if (!turn.items.delete(id)) return;
      emitStream({ kind: "item_remove", item_id: id });
    };
    const upsertItem = (id, kind, text, committed, streamable, sourceMessageId = null) => {
      if (!text?.trim()) return;
      if (!["answer", "partial_answer"].includes(kind)) text = truncate(text);
      const old = turn.items.get(id);
      if (old && old.committed && !committed && old.text === text &&
          ["answer", "partial_answer"].includes(old.kind) && ["answer", "partial_answer"].includes(kind)) return;
      if (old && old.kind === kind && old.text === text && old.committed === committed && old.streamable === streamable) return;
      // Choose Native observation order once, including the operation sent
      // to the live projection. Same-text explicit partial closure keeps its slot.
      const partialClosure = old && !old.committed && committed &&
        old.kind === "answer" && kind === "partial_answer" && old.text === text;
      const tail = !old || old.text !== text || (old.kind !== kind && !partialClosure) ||
        (kind === "answer" && committed && !old.committed) ||
        (!old.committed && !old.streamable && (committed || streamable));
      if (old && tail) turn.items.delete(id);
      const item = { id, kind, text, committed, streamable, sourceMessageId };
      turn.items.set(id, item);
      publishItem(item, tail ? "tail" : "keep", old);
    };

    // Both native callbacks supply snapshots, not a reconstruction of the
    // conversation graph. Project each eligible public source independently.
    const projectMessage = (msg, id) => {
      const next = new Set();
      const committed = msg.status === "finished_successfully" || msg.status === "finished_partial_completion";
      const content = msg.content;
      const type = content?.content_type;
      const sourceKey = key => {
        const [kind, part] = key.split(":");
        return part === undefined ? `${kind}:${id}` : `${kind}:${id}:${part}`;
      };
      const put = (key, kind, text, closed = committed, streamable = false) => {
        if (typeof text !== "string" || !text.trim()) return;
        const itemId = sourceKey(key);
        next.add(itemId);
        upsertItem(itemId, kind, text, closed, streamable, id);
      };
      const summary = (key, text, closed) => {
        if (typeof text !== "string" || !text.trim()) return;
        // Mutable summaries stream only once an eligible prefix extends.
        const old = turn.items.get(sourceKey(key));
        const streamable = Boolean(old?.streamable || (old && !closed && text.startsWith(old.text) && text.length > old.text.length));
        put(key, "reasoning_summary", text, closed, streamable);
      };
      const titles = () => extractVisibleReasoningTitles(msg).forEach((text, i, all) =>
        summary(`title:${i}`, text, committed || i + 1 < all.length));
      if (isPublicMessage(msg)) {
        const mcp = extractMcpProgressLabel(msg);
        if (mcp !== null) {
          if (mcp && msg.author?.role === "assistant") put("mcp", "reasoning_summary", mcp, committed, true);
          else if (mcp) summary("mcp", mcp, committed);
        } else if (canExposeReasoning(msg) && type === "thoughts") {
          if (Array.isArray(content.thoughts)) {
            content.thoughts.forEach((entry, i, all) => summary(`thought:${i + 1}`, formatThoughtEntry(entry),
              committed || entry?.finished === true || i + 1 < all.length));
          } else {
            summary("thought", formatThoughtEntry(content), committed);
          }
          if (!next.size) titles();
        } else if (canExposeReasoning(msg) && type === "reasoning_recap") {
          summary("recap", typeof content.content === "string" ? content.content.trim() : extractRawPartsText(msg) ?? "", committed);
        } else if (msg.channel !== "analysis") {
          if (canExposeReasoning(msg)) titles();
          if (isVisibleAssistantMessage(msg) && !messageError(msg) && ["text", "multimodal_text"].includes(type)) {
            const text = extractRawPartsText(msg);
            if (msg.channel === "commentary" || msg.metadata?.is_thinking_preamble_message === true) {
              put("commentary", "commentary", text, committed, true);
            } else if (msg.channel == null || msg.channel === "final") {
              const partial = msg.end_turn === false || msg.status === "finished_partial_completion";
              // Unfinished answer kinds are provisional hints, not wire phases.
              // Qualified closure fixes the public phase, not the request outcome.
              put("answer", partial ? "partial_answer" : "answer", text,
                partial ? committed : committedAnswerText(msg) !== null, true);
            }
          }
        }
      }
      // Revisions may withdraw or reclassify a public source. Never project
      // the newly excluded content; already delivered bytes are append-only.
      for (const item of turn.items.values()) {
        if (item.sourceMessageId === id && !next.has(item.id)) removeItem(item.id);
      }
      return next.size > 0;
    };

    const policyError = code => ["content_policy_violation", "misalignment_policy_violation", "cyber_policy", "bio_policy", "inference_hook_denied"].includes(code);
    const recordMessage = msg => {
      if (!turn.admissionGranted || !turn.chatId || scopeConflict || policyError(turn.error?.code) || !msg || typeof msg !== "object" || isTerminalTurn(turn)) return;
      const id = typeof msg.id === "string" && /^[A-Za-z0-9_-]{1,256}$/.test(msg.id) ? msg.id : null;
      if (!id) return; // malformed individual snapshot, not an execution outcome
      const submitted = submittedInputs.get(id);
      if (submitted) {
        const developerEcho = submitted.role === "developer" && msg.author?.role === "system" &&
          msg.metadata?.is_visually_hidden_from_conversation === true;
        if (msg.author?.role !== submitted.role && !developerEcho) scopeConflict = "submitted_role";
        else if (incompleteMessage(msg)) scopeConflict = "submitted_incomplete";
        else if (isPublicUser(msg) !== submitted.publicUser) scopeConflict = "submitted_visibility";
        else if (id === turn.userMessageId && !isPublicMessage(msg)) scopeConflict = "submitted_hidden";
        return;
      }
      if (id === turn.parentMessageId) return;
      // An affirmative foreign user is not a mere parent hint. Once observed,
      // no later same-chat content is attributable to this admitted stream.
      if (isPublicUser(msg)) {
        scopeConflict = "foreign_user";
        for (const item of turn.items.values()) if (!item.committed) removeItem(item.id);
        return;
      }
      const terminal = terminalMessage(msg);
      if (terminalId === id && terminal !== "settled") terminalId = null;
      if (terminal === "stopped") {
        if (terminalId || (nativeStop && nativeStop !== id)) terminalConflict = true;
        nativeStop = id;
        return;
      }
      if (msg.author?.role === "assistant" && msg.metadata?.finish_details?.type === "interrupted") {
        ambiguousStop = true;
        if (nativeStop) terminalConflict = true;
      } else if (msg.author?.role === "assistant" && messageError(msg)) {
        adverseOutcome = true;
        if (nativeStop) terminalConflict = true;
      } else if (terminal === "settled") {
        adverseOutcome = false;
        terminalId = id;
      }
      if (nativeStop) {
        if (terminal === "settled" || (isVisibleAssistantMessage(msg) && extractRawPartsText(msg)?.trim())) terminalConflict = true;
        return;
      }
      if (msg.metadata?.finish_details?.type === "interrupted") return;
      if (projectMessage(msg, id) && !messageError(msg)) {
        if (terminal === "settled" || isVisibleAssistantMessage(msg) && ["text", "multimodal_text"].includes(msg.content?.content_type)) adverseOutcome = false;
      }
    };

    // Native createCompletionStreamHandlers calls decoded(e) and update(e.update)
    // consecutively with the SAME update object. Ignore just that second delivery.
    let decodedUpdate = null;
    const handleStreamPayload = (cid, msg, isInput) => {
      if (isTerminalTurn(turn) || turn.error?.code === "native_chat_changed") return;
      if (typeof cid === "string" && cid) {
        if (turn.chatId && turn.chatId !== cid) {
          turn.finish("unknown", { code: "native_chat_changed", detail: "stream changed its original conversation identity" });
          return;
        }
        if (!turn.chatId) {
          turn.chatId = cid;
          if (turn.admissionGranted) emitIdentity({ kind: "conversation_identity", chat_id: cid });
          if (turn.stopRequest === "requested") void stopSingleTurn(turn, client);
        }
      }
      if (!isInput && msg) {
        recordMessage(msg);
      }
    };
    const observeUsage = (usage) => {
      if (
        !usage ||
        !Number.isSafeInteger(usage.input_tokens) ||
        usage.input_tokens < 0 ||
        !Number.isSafeInteger(usage.output_tokens) ||
        usage.output_tokens < 0 ||
        !Number.isSafeInteger(usage.input_tokens + usage.output_tokens)
      ) {
        return;
      }
      turn.usage = {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.input_tokens + usage.output_tokens,
      };
    };
    const observeCompletion = {
      onDecodedEvent: (ev) => {
        if (isTerminalTurn(turn)) return;
        if (!ev || typeof ev !== "object") return;
        decodedUpdate = ev.update || null;
        activity();
        observeUsage(ev.payload?.usage || ev.update?.usage);
        const updateCid = ev.update?.conversationId, payloadCid = ev.payload?.conversation_id;
        if (typeof updateCid === "string" && updateCid && typeof payloadCid === "string" && payloadCid && updateCid !== payloadCid) {
          turn.finish("unknown", { code: "native_chat_changed", detail: "callback contains conflicting conversation identities" });
          return;
        }
        const msg = ev.update?.type === "message" ? ev.update.message : ev.payload?.message;
        handleStreamPayload(updateCid || payloadCid, msg, ev.isInputMessage === true || ev.update?.isInputMessage === true);
      },
      onUpdate: (update) => {
        if (isTerminalTurn(turn) || !update || typeof update !== "object") return;
        if (update === decodedUpdate) { decodedUpdate = null; return; }
        decodedUpdate = null;
        activity();
        observeUsage(update.usage);
        if (update.type === "message" && update.message) {
          handleStreamPayload(update.conversationId, update.message, update.isInputMessage === true);
        } else if (typeof update.conversationId === "string" && update.conversationId) {
          handleStreamPayload(update.conversationId, null, false);
        }
      },
    };

    const settleItems = () => {
      // Only the last unfinished answer candidate can become a final item
      // from done alone. Earlier unfinished text is already partial output.
      const answers = [...turn.items.values()].filter(item => item.kind === "answer");
      const final = terminalId ? null : answers.at(-1);
      for (const item of answers) {
        if (!item.committed && item !== final) item.kind = "partial_answer";
      }
      const finals = answers.filter(item => item.kind === "answer");
      const overBound = boundedAnswerText(finals.map(item => item.text)) === null;
      for (const item of turn.items.values()) {
        if ((item.kind === "answer" && overBound) || (item.kind === "partial_answer" &&
            new TextEncoder().encode(item.text).byteLength > MAX_FINAL_BYTES)) {
          turn.error = { code: "native_content_bound", detail: "answer exceeds 1 MiB UTF-8 limit" };
          turn.items.delete(item.id);
          continue;
        }
        item.committed = true;
      }
      turn.messageId = terminalId || final?.sourceMessageId || null;
    };

    const rejectTurn = (error) => {
      turn.finish("rejected", error);
      return turnSnapshot(turn);
    };
    const stopBeforeDispatch = () => turn.state === "rejected";
    const transportFailure = (err) => {
      if (isTerminalTurn(turn) || turn.error?.code === "native_chat_changed") return;
      if (err?.responseStatus === 429) transportCounts.native_status_429_events++;
      const code = err?.errorCode || (err?.responseStatus ? `backend_http_${err.responseStatus}` : "completion_stream_error");
      const retry_after = noteRetryAfter(err, err?.responseStatus === 429 || code === "backend_http_429");
      if (policyError(turn.error?.code) || (turn.state === "unknown" && turn.error && !err?.errorCode && !err?.responseStatus)) return;
      turn.finish("unknown", { code: String(code),
        detail: truncate(String(err?.error || err?.message || "completion transport outcome unknown"), 512),
        ...(retry_after ? { retry_after } : {}) });
    };
    try {
      if (stopBeforeDispatch()) return turnSnapshot(turn);
      if (missedRemoteSyncText && syncedRemoteNode) {
        upsertItem(`sync:${chatId}:${syncedRemoteNode}`, "commentary", missedRemoteSyncText, true, false);
      }
      const limited = await sendBudget.acquire(stopBeforeDispatch);
      if (stopBeforeDispatch()) return turnSnapshot(turn);
      if (limited) return rejectTurn({ code: limited.error, detail: limited.text, retry_after: limited.retry_after });
      if (Date.now() < retryAfterUntil) {
        return rejectTurn({ code: "backend_http_429", detail: "Retry-After cooldown",
          retry_after: String(remainingRetryAfterSecs()) });
      }
      turn.dispatched = true;
      transportCounts.native_start_calls++;
      const start = client.startCompletionStream({
        request: requestPayload,
        expectedAccountId: dispatchAccountId,
        beforeFirstDispatch,
        startupSignal: turn.startup.signal,
        turnTraceId: newUuid(),
        ...observeCompletion,
        onEarlyStreamHandoff: cid => handleStreamPayload(cid, null, false),
        onComplete: (result) => {
          if (isTerminalTurn(turn) || turn.error?.code === "native_chat_changed") return;
          let reason = null;
          if (!turn.admissionGranted) reason = "unadmitted";
          else if (result?.reason !== "done") reason = "non_done";
          else if (!turn.chatId) reason = "no_chat_id";
          else if (scopeConflict) reason = `contradicted:${scopeConflict}`;
          else if (terminalConflict) reason = "contradictory_terminal";
          else if (ambiguousStop) reason = "unqualified_stop";
          else if (adverseOutcome && !nativeStop) reason = "native_error_unresolved";
          else if (policyError(turn.error?.code)) reason = "native_policy_refusal";
          if (reason) {
            turn.finish("unknown", turn.error || { code: "completion_outcome_unknown",
              detail: `native completion lacks authoritative terminal evidence (${reason})` });
            return;
          }
          if (nativeStop) {
            turn.messageId = nativeStop;
            turn.finish("stopped");
            return;
          }
          turn.error = null;
          observeUsage(result?.usage);
          settleItems();
          turn.finish("settled", turn.error);
        },
        onError: transportFailure,
        onRecoverableError: err => {
          if (isTerminalTurn(turn)) return;
          activity();
          if (err?.responseStatus === 429) transportCounts.native_status_429_events++;
          noteRetryAfter(err, err?.responseStatus === 429);
        },
        // These are native transport observations, including recoverable
        // closure. Only the final onError/onComplete determines our result.
        onPrematureTermination: activity,
        onTransportClose: activity,
      });
      // While handle or stop delivery is pending, only a terminal outcome can
      // release the original evaluation and its admission identity route.
      await Promise.race([terminalPromise, Promise.resolve(start).then(handle => {
        if (isTerminalTurn(turn) || !handle || typeof handle !== "object") return;
        turn.requestId = handle.streamRequestId || null;
        turn.conduitToken = handle.prepareResponse?.conduit_token || null;
        if (turn.stopRequest === "requested") return stopSingleTurn(turn, client);
      })]);
    } catch (err) {
      // The qualified native startup checks throw this exact signal reason
      // before initial fetch. A generic transport error is not such proof.
      if (!turn.admissionGranted && turn.startup.signal.aborted && err === turn.startup.signal.reason) {
        rejectTurn({ code: "chatgpt_generation_stopped", detail: "native startup cancelled before admission" });
      } else {
        transportFailure(err);
      }
    }

    // A native stream handle can precede the awaited first-dispatch hook.
    // Control's progress wait starts only after admission or an outcome;
    // the existing CDP request deadline still bounds the whole exchange.
    // Returning in_progress without admission would discard the ACK route.
    if (turn.state === "in_progress" && !turn.admissionGranted) {
      await Promise.race([admissionPromise, observationPromise]);
    }
    const waitMs = Math.max(0, Math.min(300000, Number(opts.wait_ms ?? 30000)));
    if (opts.push_events) {
      await observationPromise;
    } else if (waitMs > 0 && turn.state === "in_progress") {
      let timer;
      try {
        await Promise.race([
          observationPromise,
          new Promise((resolve) => {
            timer = setTimeout(resolve, waitMs);
          }),
        ]);
      } finally {
        clearTimeout(timer);
      }
    }

    return turnSnapshot(turn);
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

  async function accountMemberships(operation, cancelled) {
    const check = await apiFetch(accountCheckPath, undefined, undefined, operation, cancelled);
    const invalid = () => ({accounts: [], ordering: [], error: backendFailure(check,
      "account_membership_invalid", "native membership inventory is incomplete or inconsistent")});
    if (!check.ok) return {accounts: [], ordering: [], error: backendFailure(check)};
    const record = value => value && typeof value === "object" && !Array.isArray(value);
    const map = check.json?.accounts;
    const ordering = check.json?.account_ordering === undefined ? [] : check.json.account_ordering;
    if (!record(map) || !Array.isArray(ordering) ||
        new Set(ordering).size !== ordering.length ||
        ordering.some(id => !validAccountId(id) || !Object.hasOwn(map,id))) return invalid();
    const accounts = [];
    for (const [key, entry] of Object.entries(map)) {
      const acc = entry?.account;
      if (!record(entry) || !record(acc) ||
          (acc.account_id != null && !validAccountId(acc.account_id)) ||
          (acc.is_deactivated !== undefined && typeof acc.is_deactivated !== "boolean") ||
          (entry.can_access_with_session !== undefined && typeof entry.can_access_with_session !== "boolean")) return invalid();
      if (key === "default") {
        // Native inventory's default is an alias, never a candidate pin.
        if (acc.account_id != null && !Object.hasOwn(map,acc.account_id)) return invalid();
        continue;
      }
      if (!validAccountId(key) || (acc.account_id != null && acc.account_id !== key)) return invalid();
      accounts.push({
        id: key,
        name: acc.name || null,
        structure: acc.structure || null,
        plan_type: acc.plan_type || entry.entitlement?.subscription_plan || null,
        is_deactivated: acc.is_deactivated === true,
        can_access_with_session: entry.can_access_with_session,
      });
    }
    return {accounts, ordering};
  }

  async function resolveChatGptAccounts(preferredAccountId) {
    const explicit = typeof preferredAccountId === "string" && preferredAccountId.trim();
    const memberships = await accountMemberships();
    const resolved = explicit ? {id: explicit} : await resolveNativeAccount(null, null, memberships);
    const {accounts, ordering} = memberships;
    return {accountId: resolved.id || null, accounts, ordering, error: resolved.id ? null : resolved};
  }

  async function verifiedNativeAccountForUser(userId, memberships, operation, cancelled) {
    // Membership/order proves neither active account nor a negative identity.
    const { accounts, error } = memberships || await accountMemberships(operation, cancelled);
    if (cancelled?.()) return backendFailure(cancelledRead());
    if (error) return error;
    const candidates = accounts.filter(account => !account.is_deactivated && account.can_access_with_session !== false);
    let verifiedId = null;
    for (const {id} of candidates) {
      const scoped = await apiFetch("/me", accountScope(id), undefined, operation, cancelled);
      if (cancelled?.()) return backendFailure(cancelledRead());
      // Only the AppHost's typed pre-request guard proves a nonmatching pin.
      if (!scoped.ok && scoped.status === 409 && scoped.native_error_code === "account_changed" && !scoped.retry_after) continue;
      if (!scoped.ok) return backendFailure(scoped);
      if (scoped.json?.id !== userId || (scoped.json.account_id != null && scoped.json.account_id !== id)) {
        return backendFailure(scoped, "pinned_account_unavailable", "scoped account identity is missing or inconsistent");
      }
      if (verifiedId !== null) return {id: null};
      verifiedId = id;
    }
    return {id: verifiedId};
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

  async function fetchAccessibleConnectorDetails(
    headers,
    includeDetails,
    { tunnelId = null, tunnelOnly = false, includeActions = true } = {}
  ) {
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
      const targetTunnel = typeof tunnelId === "string" && tunnelId.trim() ? tunnelId.trim() : null;
      let candidates = visibleLinks;
      if (targetTunnel || tunnelOnly) {
        const custom = visibleLinks.filter(
          (l) => typeof l.connector_id === "string" && l.connector_id.startsWith("asdk_app_")
        );
        const nonCustom = visibleLinks.filter(
          (l) => !(typeof l.connector_id === "string" && l.connector_id.startsWith("asdk_app_"))
        );
        // Prioritize no-auth custom MCP apps first so tunnel resolution stops in 1..3 reads.
        custom.sort((a, b) => (a.auth_type === "NONE" ? 0 : 1) - (b.auth_type === "NONE" ? 0 : 1));
        candidates = tunnelOnly ? custom : [...custom, ...nonCustom];
      }
      const actionsFlag = includeActions ? "true" : "false";
      const seen = new Set();
      for (const link of candidates.slice(0, 40)) {
        const cid = link.connector_id;
        if (!cid || seen.has(cid)) continue;
        seen.add(cid);
        const det = await apiFetch(
          `/aip/connectors/${encodeURIComponent(cid)}?include_actions=${actionsFlag}`,
          { method: "GET", headers },
          15000
        );
        if (det.ok && det.json) {
          const c = det.json;
          const item = {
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
          };
          if (targetTunnel) {
            if (item.tunnel_id === targetTunnel) {
              connectors.push(item);
              break;
            }
          } else if (!tunnelOnly || item.tunnel_id) {
            connectors.push(item);
          }
        } else {
          lookupError ??= det;
          if (!targetTunnel && !tunnelOnly) {
            connectors.push({
              id: cid,
              name: link.name || "",
              link_id: link.id || null,
              auth_status: link.auth_status || null,
              detail_status: det.status,
            });
          }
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
    const { accountId, accounts, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return {state: "error", ...error};
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);
    const targetTunnel = typeof opts.tunnel_id === "string" && opts.tunnel_id.trim() ? opts.tunnel_id.trim() : null;
    const tunnelOnly = opts.tunnel_only === true;
    const includeActions = opts.include_actions !== false;

    let tunnelsRes = { ok: true, status: 200, text: "" };
    let tunnels = [];
    if (!targetTunnel && !tunnelOnly) {
      tunnelsRes = await apiFetch("/aip/connectors/mcp/tunnels", { method: "GET", headers }, 15000);
      tunnels =
        tunnelsRes.ok && tunnelsRes.json && Array.isArray(tunnelsRes.json.tunnels)
          ? tunnelsRes.json.tunnels
          : [];
    }
    const includeDetails = opts.include_details !== false;
    const accessible = await fetchAccessibleConnectorDetails(headers, includeDetails, {
      tunnelId: targetTunnel,
      tunnelOnly,
      includeActions,
    });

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

    const { accountId, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return {state: "error", ...error};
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
    const { accountId, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return {state: "error", ...error};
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

  function encodeQuery(params) {
    const parts = [];
    for (const [k, v] of Object.entries(params)) {
      if (v === undefined || v === null || v === "") continue;
      parts.push(`${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`);
    }
    return parts.join("&");
  }

  function sanitizeControlPayload(value, depth = 0) {
    if (depth > 8 || value === null || value === undefined) return value;
    if (Array.isArray(value)) {
      return value.slice(0, 200).map((item) => sanitizeControlPayload(item, depth + 1));
    }
    if (typeof value !== "object") return value;
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      if (
        /^(download_url|content_url|thumbnail_url|presigned_url|signed_url|access_token|refresh_token|id_token|session_token|password|passwords|secret|api_key|cookie|cookies)$/i.test(
          k
        )
      ) {
        continue;
      }
      out[k] = sanitizeControlPayload(v, depth + 1);
    }
    return out;
  }

  async function resolveScopedAccountHeaders(preferredAccountId) {
    const native = await nativeAccountIdentity();
    if (preferredAccountId) {
      if (!validAccountId(preferredAccountId)) {
        return { error: { state: "error", error: "invalid_account_id", detail: "invalid account_id" } };
      }
      return {
        accountId: preferredAccountId,
        headers: { "ChatGPT-Account-ID": preferredAccountId },
      };
    }
    if (native && native.id) {
      return {
        accountId: native.id,
        headers: { "ChatGPT-Account-ID": native.id },
      };
    }
    return { accountId: null, headers: {} };
  }

  async function deleteConnector(opts = {}) {
    const connectorId = typeof opts.connector_id === "string" ? opts.connector_id.trim() : "";
    if (!connectorId) {
      return { state: "error", error: "connector_id_required", detail: "connector_id is required" };
    }
    const { accountId, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return { state: "error", ...error };
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);
    const unlinkOnly = opts.unlink_only === true;

    if (unlinkOnly) {
      let linkId = typeof opts.link_id === "string" && opts.link_id.trim() ? opts.link_id.trim() : null;
      if (!linkId) {
        const linkRes = await apiFetch(
          `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
          { method: "GET", headers },
          15000
        );
        if (linkRes.ok && linkRes.json && linkRes.json.link && linkRes.json.link.id) {
          linkId = linkRes.json.link.id;
        }
      }
      const delRes = linkId
        ? await apiFetch(
            `/aip/connectors/links/${encodeURIComponent(linkId)}`,
            { method: "DELETE", headers },
            20000
          )
        : await apiFetch(
            "/aip/connectors/links",
            {
              method: "DELETE",
              headers,
              body: JSON.stringify({ connector_id: connectorId }),
            },
            20000
          );
      if (!delRes.ok) return backendFailure(delRes);
      const cacheInvalidated = await invalidateConnectorQueries();
      return {
        state: "ok",
        account_id: accountId,
        connector_id: connectorId,
        link_id: linkId,
        mode: "unlink",
        unlinked: true,
        deleted: false,
        cache_invalidated: cacheInvalidated,
      };
    }

    const delRes = await apiFetch(
      `/aip/connectors/${encodeURIComponent(connectorId)}`,
      { method: "DELETE", headers },
      25000
    );
    if (!delRes.ok) return backendFailure(delRes);
    const cacheInvalidated = await invalidateConnectorQueries();
    return {
      state: "ok",
      account_id: accountId,
      connector_id: connectorId,
      mode: "delete",
      unlinked: true,
      deleted: true,
      cache_invalidated: cacheInvalidated,
    };
  }

  async function updateConnector(opts = {}) {
    const connectorId = typeof opts.connector_id === "string" ? opts.connector_id.trim() : "";
    if (!connectorId) {
      return { state: "error", error: "connector_id_required", detail: "connector_id is required" };
    }
    const { accountId, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return { state: "error", ...error };
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);
    const updated = [];

    if (typeof opts.name === "string") {
      const name = opts.name.trim();
      if (!name || name.length > 120) {
        return { state: "error", error: "invalid_connector_name", detail: "name must be 1..=120 chars" };
      }
      const res = await apiFetch(
        `/aip/connectors/${encodeURIComponent(connectorId)}/name`,
        { method: "PATCH", headers, body: JSON.stringify({ name }) },
        20000
      );
      if (!res.ok) return backendFailure(res);
      updated.push("name");
    }

    if (typeof opts.description === "string") {
      const res = await apiFetch(
        `/aip/connectors/${encodeURIComponent(connectorId)}/description`,
        { method: "PATCH", headers, body: JSON.stringify({ description: opts.description }) },
        20000
      );
      if (!res.ok) return backendFailure(res);
      updated.push("description");
    }

    if (opts.apps_privacy_control !== undefined) {
      let linkId = typeof opts.link_id === "string" && opts.link_id.trim() ? opts.link_id.trim() : null;
      if (!linkId) {
        const linkRes = await apiFetch(
          `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
          { method: "GET", headers },
          15000
        );
        if (linkRes.ok && linkRes.json && linkRes.json.link && linkRes.json.link.id) {
          linkId = linkRes.json.link.id;
        }
      }
      if (!linkId) {
        return { state: "error", error: "connector_not_linked", detail: "connector has no active link" };
      }
      const res = await apiFetch(
        `/aip/connectors/links/${encodeURIComponent(linkId)}`,
        {
          method: "PATCH",
          headers,
          body: JSON.stringify({ apps_privacy_control: opts.apps_privacy_control }),
        },
        20000
      );
      if (!res.ok) return backendFailure(res);
      updated.push("apps_privacy_control");
    }

    if (updated.length === 0) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "at least one of name, description, or apps_privacy_control is required",
      };
    }
    const cacheInvalidated = await invalidateConnectorQueries();
    return {
      state: "ok",
      account_id: accountId,
      connector_id: connectorId,
      updated,
      cache_invalidated: cacheInvalidated,
    };
  }

  async function connectorActions(opts = {}) {
    const connectorId = typeof opts.connector_id === "string" ? opts.connector_id.trim() : "";
    if (!connectorId) {
      return { state: "error", error: "connector_id_required", detail: "connector_id is required" };
    }
    const { accountId, error } = await resolveChatGptAccounts(opts.account_id);
    if (error) return { state: "error", ...error };
    const sku = typeof opts.sku === "string" && opts.sku.trim() ? opts.sku.trim() : "CONNECTOR_SETTING";
    const headers = connectorHeaders(accountId, sku);

    let linkId = typeof opts.link_id === "string" && opts.link_id.trim() ? opts.link_id.trim() : null;
    if (!linkId) {
      const linkRes = await apiFetch(
        `/aip/connectors/${encodeURIComponent(connectorId)}/link`,
        { method: "GET", headers },
        15000
      );
      if (linkRes.ok && linkRes.json && linkRes.json.link && linkRes.json.link.id) {
        linkId = linkRes.json.link.id;
      }
    }
    const qs = encodeQuery({ discover_tools: "true", ...(linkId ? { link_id: linkId } : {}) });
    const res = await apiFetch(
      `/aip/connectors/${encodeURIComponent(connectorId)}/actions?${qs}`,
      { method: "GET", headers },
      25000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      account_id: accountId,
      connector_id: connectorId,
      link_id: linkId,
      dynamic_tools: Boolean(res.json.dynamic_tools),
      actions: Array.isArray(res.json.actions) ? sanitizeControlPayload(res.json.actions) : [],
    };
  }

  async function searchChats(opts = {}) {
    const query = typeof opts.query === "string" ? opts.query.trim() : "";
    if (!query) {
      return { state: "error", error: "invalid_arguments", detail: "query is required" };
    }
    const qs = encodeQuery({
      query,
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
    });
    const res = await apiFetch(`/conversations/search?${qs}`, undefined, 20000);
    if (!res.ok || !res.json) return backendFailure(res);
    const items = Array.isArray(res.json.items) ? res.json.items : [];
    return {
      state: "ok",
      query,
      items: items.map((c) => ({
        conversation_id: c.conversation_id || c.id || null,
        title: c.title || "",
        update_time: c.update_time || null,
        is_archived: Boolean(c.is_archived),
        payload: sanitizeControlPayload(c.payload || null),
      })),
      next_cursor: res.json.cursor || null,
    };
  }

  async function updateChat(opts = {}) {
    const chatId = typeof opts.chat_id === "string" ? opts.chat_id.trim() : "";
    if (!chatId) {
      return { state: "error", error: "invalid_arguments", detail: "chat_id is required" };
    }
    const body = {};
    if (typeof opts.archived === "boolean") body.is_archived = opts.archived;
    if (typeof opts.starred === "boolean") body.is_starred = opts.starred;
    if (Object.hasOwn(opts, "project_id")) {
      body.gizmo_id = opts.project_id === null ? "" : String(opts.project_id);
    }
    if (Object.keys(body).length === 0) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "at least one of archived, starred, or project_id is required",
      };
    }
    const qs = encodeQuery({
      expected_project_id:
        typeof opts.expected_project_id === "string" ? opts.expected_project_id.trim() : "",
    });
    const suffix = qs ? `?${qs}` : "";
    const res = await apiFetch(
      `/conversation/${encodeURIComponent(chatId)}${suffix}`,
      { method: "PATCH", body: JSON.stringify(body) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", chat_id: chatId, updated: body };
  }

  async function deleteChat(opts = {}) {
    const chatId = typeof opts.chat_id === "string" ? opts.chat_id.trim() : "";
    if (!chatId) {
      return { state: "error", error: "invalid_arguments", detail: "chat_id is required" };
    }
    const qs = opts.delete_artifacts
      ? "?delete_generated_artifacts=true&delete_uploaded_artifacts=true"
      : "";
    const res = await apiFetch(
      `/conversation/id/${encodeURIComponent(chatId)}${qs}`,
      { method: "DELETE" },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", chat_id: chatId, deleted: true };
  }

  async function branchChat(opts = {}) {
    const chatId = typeof opts.chat_id === "string" ? opts.chat_id.trim() : "";
    const messageId = typeof opts.message_id === "string" ? opts.message_id.trim() : "";
    if (!chatId || !messageId) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "chat_id and message_id are required",
      };
    }
    const res = await apiFetch(
      "/conversation/new_branch",
      {
        method: "POST",
        body: JSON.stringify({ conversation_id: chatId, message_id: messageId }),
      },
      25000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    const conv = res.json.conversation || res.json;
    return {
      state: "ok",
      source_chat_id: chatId,
      message_id: messageId,
      new_chat_id: conv.conversation_id || conv.id || null,
      title: conv.title || null,
    };
  }

  async function listChatFiles(opts = {}) {
    const chatId = typeof opts.chat_id === "string" ? opts.chat_id.trim() : "";
    if (!chatId) {
      return { state: "error", error: "invalid_arguments", detail: "chat_id is required" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(200, Number(opts.limit) || 50));
    const qs = encodeQuery({
      limit,
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
    });
    const res = await apiFetch(
      `/conversations/${encodeURIComponent(chatId)}/files?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      chat_id: chatId,
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function lockChat(opts = {}) {
    const chatId = typeof opts.chat_id === "string" ? opts.chat_id.trim() : "";
    if (!chatId || typeof opts.locked !== "boolean") {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "chat_id and boolean locked are required",
      };
    }
    const path = opts.locked
      ? `/conversation/${encodeURIComponent(chatId)}/lock`
      : `/conversation/${encodeURIComponent(chatId)}/unlock_permanently`;
    const res = await apiFetch(path, { method: "POST", body: JSON.stringify({}) }, 20000);
    if (!res.ok) return backendFailure(res);
    return { state: "ok", chat_id: chatId, locked: opts.locked };
  }

  async function updateProject(opts = {}) {
    const projectId = typeof opts.project_id === "string" ? opts.project_id.trim() : "";
    if (!validProjectId(projectId)) {
      return { state: "error", error: "invalid_project_id", detail: "invalid project_id" };
    }
    const body = {};
    for (const key of ["name", "instructions", "emoji", "theme", "memory_scope"]) {
      if (opts[key] !== undefined) body[key] = opts[key];
    }
    if (Object.keys(body).length === 0) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "at least one project field is required",
      };
    }
    const res = await apiFetch(
      `/projects/${encodeURIComponent(projectId)}`,
      { method: "PATCH", body: JSON.stringify(body) },
      25000
    );
    if (!res.ok) return backendFailure(res);
    if (res.json && res.json.error) {
      return { state: "error", error: "project_update_failed", detail: String(res.json.error) };
    }
    return {
      state: "ok",
      project_id: projectId,
      updated: Object.keys(body),
      project: sanitizeControlPayload(res.json || null),
    };
  }

  async function deleteProject(opts = {}) {
    const projectId = typeof opts.project_id === "string" ? opts.project_id.trim() : "";
    if (!validProjectId(projectId)) {
      return { state: "error", error: "invalid_project_id", detail: "invalid project_id" };
    }
    const res = await apiFetch(`/gizmos/${encodeURIComponent(projectId)}`, { method: "DELETE" }, 25000);
    if (!res.ok) return backendFailure(res);
    return { state: "ok", project_id: projectId, deleted: true };
  }

  async function projectMemberships(opts = {}) {
    const ids = Array.isArray(opts.chat_ids)
      ? opts.chat_ids.filter((x) => typeof x === "string" && x.trim()).slice(0, 100)
      : [];
    if (ids.length === 0) {
      return { state: "error", error: "invalid_arguments", detail: "chat_ids array is required" };
    }
    const res = await apiFetch(
      "/projects/conversation-memberships",
      { method: "POST", body: JSON.stringify({ conversation_ids: ids }) },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      project_ids: sanitizeControlPayload(res.json.project_ids || {}),
    };
  }

  async function listProjectFiles(opts = {}) {
    const projectId = typeof opts.project_id === "string" ? opts.project_id.trim() : "";
    if (!validProjectId(projectId)) {
      return { state: "error", error: "invalid_project_id", detail: "invalid project_id" };
    }
    const res = await apiFetch(
      `/projects/${encodeURIComponent(projectId)}/files`,
      { method: "GET" },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      project_id: projectId,
      files: sanitizeControlPayload(res.json.files || res.json.items || res.json),
    };
  }

  async function dotPrimary(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch("/tbo/primary", { method: "GET", headers: scoped.headers }, 20000);
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      account_id: scoped.accountId,
      primary: sanitizeControlPayload(res.json),
    };
  }

  async function dotGet(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(dotId);
    const res = await apiFetch(`/tbo/${enc}`, { method: "GET", headers: scoped.headers }, 20000);
    if (!res.ok || !res.json) return backendFailure(res);
    const out = {
      state: "ok",
      dot_id: dotId,
      dot: sanitizeControlPayload(res.json),
    };
    if (opts.include_status === true) {
      const [envRes, compRes, rootRes] = await Promise.all([
        apiFetch(`/tbo/${enc}/environment/status`, { method: "GET", headers: scoped.headers }, 15000),
        apiFetch(`/tbo/${enc}/computers?include_cloud=false`, { method: "GET", headers: scoped.headers }, 15000),
        apiFetch(`/tbo/${enc}/root-thread`, { method: "GET", headers: scoped.headers }, 15000),
      ]);
      out.environment_status = envRes.ok ? sanitizeControlPayload(envRes.json) : { error: envRes.status };
      out.computers = compRes.ok ? sanitizeControlPayload(compRes.json) : { error: compRes.status };
      out.root_thread = rootRes.ok ? sanitizeControlPayload(rootRes.json) : { error: rootRes.status };
    }
    return out;
  }

  async function dotThreads(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 50));
    const qs = encodeQuery({
      limit,
      include_hidden: "false",
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
    });
    const enc = encodeURIComponent(dotId);
    const [threadsRes, rootRes] = await Promise.all([
      apiFetch(`/tbo/${enc}/threads?${qs}`, { method: "GET", headers: scoped.headers }, 20000),
      apiFetch(`/tbo/${enc}/root-thread`, { method: "GET", headers: scoped.headers }, 15000),
    ]);
    if (!threadsRes.ok || !threadsRes.json) return backendFailure(threadsRes);
    return {
      state: "ok",
      dot_id: dotId,
      root_thread_id: rootRes.ok && rootRes.json ? rootRes.json.root_thread_id || null : null,
      items: Array.isArray(threadsRes.json.items) ? sanitizeControlPayload(threadsRes.json.items) : [],
      next_cursor: threadsRes.json.cursor || null,
    };
  }

  async function dotActivity(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const enc = encodeURIComponent(dotId);
    const topicId = typeof opts.topic_id === "string" && opts.topic_id.trim() ? opts.topic_id.trim() : null;
    const cursorStr = typeof opts.cursor === "string" ? opts.cursor.trim() : "";
    if (topicId) {
      const qs = encodeQuery({ limit, cursor: cursorStr });
      const res = await apiFetch(
        `/tbo/${enc}/activity/topics/${encodeURIComponent(topicId)}/items?${qs}`,
        { method: "GET", headers: scoped.headers },
        20000
      );
      if (!res.ok || !res.json) return backendFailure(res);
      return {
        state: "ok",
        dot_id: dotId,
        topic_id: topicId,
        items: sanitizeControlPayload(res.json.items || res.json.data || []),
        next_cursor: res.json.cursor || null,
      };
    }
    const qs = encodeQuery({ limit, cursor: cursorStr, include_computer_use: "true" });
    const res = await apiFetch(
      `/tbo/${enc}/activity/topics?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      dot_id: dotId,
      topics: sanitizeControlPayload(res.json.data || res.json.items || []),
      next_cursor: res.json.cursor || null,
    };
  }

  async function dotRuntime(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    const action = typeof opts.action === "string" ? opts.action.trim() : "";
    if (!dotId || !["wake", "pause", "resume"].includes(action)) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "dot_id and action (wake|pause|resume) are required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(dotId);
    let path;
    let body;
    if (action === "wake") {
      path = `/tbo/${enc}/environment/wake`;
      body = undefined;
    } else if (action === "pause") {
      path = `/tbo/${enc}/runtime/pause`;
      body = undefined;
    } else {
      path = `/tbo/${enc}/runtime/resume`;
      body = opts.clear_safety_flag === true ? JSON.stringify({ clear_safety_flag: true }) : undefined;
    }
    const res = await apiFetch(
      path,
      { method: "POST", headers: scoped.headers, ...(body ? { body } : {}) },
      30000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      dot_id: dotId,
      action,
      result: sanitizeControlPayload(res.json || {}),
    };
  }

  async function dotStartThread(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      `/tbo/start_dot_thread/${encodeURIComponent(dotId)}`,
      { method: "POST", headers: scoped.headers },
      30000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", dot_id: dotId, result: sanitizeControlPayload(res.json || {}) };
  }

  async function dotDm(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const dmRes = await apiFetch(
      `/messaging/dots/${encodeURIComponent(dotId)}/dm`,
      { method: "POST", headers: scoped.headers },
      25000
    );
    if (!dmRes.ok || !dmRes.json) return backendFailure(dmRes);
    const roomId = dmRes.json.id || dmRes.json.room_id || null;
    if (typeof opts.text === "string" && opts.text.trim() && roomId) {
      const sent = await dotRoomSend({
        room_id: roomId,
        text: opts.text,
        account_id: opts.account_id,
      });
      if (sent.state !== "ok") return sent;
      return { state: "ok", dot_id: dotId, room_id: roomId, message: sent.message };
    }
    return { state: "ok", dot_id: dotId, room_id: roomId, room: sanitizeControlPayload(dmRes.json) };
  }

  async function dotRoomMessages(opts = {}) {
    const roomId = typeof opts.room_id === "string" ? opts.room_id.trim() : "";
    if (!roomId) return { state: "error", error: "invalid_arguments", detail: "room_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const qs = encodeQuery({
      limit,
      before: typeof opts.before === "string" ? opts.before.trim() : "",
      after: typeof opts.after === "string" ? opts.after.trim() : "",
    });
    const res = await apiFetch(
      `/messaging/rooms/${encodeURIComponent(roomId)}/messages?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      room_id: roomId,
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
    };
  }

  async function dotRoomSend(opts = {}) {
    const roomId = typeof opts.room_id === "string" ? opts.room_id.trim() : "";
    const text = typeof opts.text === "string" ? opts.text.trim() : "";
    if (!roomId || !text) {
      return { state: "error", error: "invalid_arguments", detail: "room_id and text are required" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const headers = {
      ...scoped.headers,
      "x-openai-client-time-zone": Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
    };
    const res = await apiFetch(
      `/messaging/rooms/${encodeURIComponent(roomId)}/messages`,
      {
        method: "POST",
        headers,
        body: JSON.stringify({ content: { text, attachments: [] } }),
      },
      25000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", room_id: roomId, message: sanitizeControlPayload(res.json || {}) };
  }

  async function dotAutomationsList(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    if (!dotId) return { state: "error", error: "invalid_arguments", detail: "dot_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 50));
    const qs = encodeQuery({
      limit,
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
    });
    const res = await apiFetch(
      `/tbo/${encodeURIComponent(dotId)}/automations?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      dot_id: dotId,
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function dotAutomationManage(opts = {}) {
    const dotId = typeof opts.dot_id === "string" ? opts.dot_id.trim() : "";
    const action = typeof opts.action === "string" ? opts.action.trim() : "";
    if (!dotId || !["create", "set_status", "remove"].includes(action)) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "dot_id and action (create|set_status|remove) are required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(dotId);
    let path;
    let body;
    if (action === "create") {
      const prompt = typeof opts.prompt === "string" ? opts.prompt.trim() : "";
      if (!prompt) {
        return { state: "error", error: "invalid_arguments", detail: "prompt is required for create" };
      }
      const title =
        typeof opts.title === "string" && opts.title.trim()
          ? opts.title.trim().slice(0, 80)
          : prompt.replace(/\s+/g, " ").slice(0, 80);
      path = `/tbo/${enc}/automations`;
      body = {
        title,
        prompt,
        is_enabled: opts.is_enabled !== false,
        notifications_enabled: opts.notifications_enabled !== false,
        email_enabled: Boolean(opts.email_enabled),
        default_timezone:
          (typeof opts.timezone === "string" && opts.timezone.trim()) ||
          Intl.DateTimeFormat().resolvedOptions().timeZone ||
          "UTC",
        ...(typeof opts.schedule === "string" && opts.schedule.trim()
          ? { schedule: opts.schedule.trim() }
          : {}),
      };
    } else if (action === "set_status") {
      const automationId = typeof opts.automation_id === "string" ? opts.automation_id.trim() : "";
      if (!automationId || typeof opts.is_enabled !== "boolean") {
        return {
          state: "error",
          error: "invalid_arguments",
          detail: "automation_id and boolean is_enabled are required",
        };
      }
      path = `/tbo/${enc}/automations/set_status`;
      body = { jawbone_id: automationId, is_enabled: opts.is_enabled };
    } else {
      const automationId = typeof opts.automation_id === "string" ? opts.automation_id.trim() : "";
      if (!automationId) {
        return { state: "error", error: "invalid_arguments", detail: "automation_id is required" };
      }
      path = `/tbo/${enc}/automations/remove`;
      body = { automation_id: automationId };
    }
    const res = await apiFetch(
      path,
      { method: "POST", headers: scoped.headers, body: JSON.stringify(body) },
      25000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      dot_id: dotId,
      action,
      result: sanitizeControlPayload(res.json || {}),
    };
  }

  async function listMemories(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      "/memories?include_memory_entries=true",
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      account_id: scoped.accountId,
      memories: sanitizeControlPayload(res.json.memories || res.json.items || res.json),
    };
  }

  async function deleteMemory(opts = {}) {
    const memoryId = typeof opts.memory_id === "string" ? opts.memory_id.trim() : "";
    if (!memoryId) {
      return { state: "error", error: "invalid_arguments", detail: "memory_id is required" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      `/memories/${encodeURIComponent(memoryId)}`,
      { method: "DELETE", headers: scoped.headers },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", memory_id: memoryId, deleted: true };
  }

  async function updateMemoryStatus(opts = {}) {
    const memoryId = typeof opts.memory_id === "string" ? opts.memory_id.trim() : "";
    const statusVal = typeof opts.status === "string" ? opts.status.trim() : "";
    if (!memoryId || !statusVal) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "memory_id and status are required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      `/memories/${encodeURIComponent(memoryId)}/status`,
      { method: "PATCH", headers: scoped.headers, body: JSON.stringify({ status: statusVal }) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", memory_id: memoryId, status: statusVal };
  }

  async function getInstructions(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      "/user_system_messages",
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      account_id: scoped.accountId,
      instructions: sanitizeControlPayload(res.json),
    };
  }

  async function updateInstructions(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const allowed = [
      "about_user_message",
      "about_model_message",
      "enabled",
      "name_user_message",
      "role_user_message",
      "traits_model_message",
      "other_user_message",
    ];
    const body = {};
    for (const key of allowed) {
      if (opts[key] !== undefined) body[key] = opts[key];
    }
    if (Object.keys(body).length === 0) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "at least one instruction field is required",
      };
    }
    const res = await apiFetch(
      "/user_system_messages",
      { method: "PATCH", headers: scoped.headers, body: JSON.stringify(body) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      account_id: scoped.accountId,
      instructions: sanitizeControlPayload(res.json || body),
    };
  }

  async function listAutomations(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const qs = encodeQuery({
      limit,
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
      filter: typeof opts.filter === "string" ? opts.filter.trim() : "",
    });
    const res = await apiFetch(
      `/automations?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function manageAutomation(opts = {}) {
    const action = typeof opts.action === "string" ? opts.action.trim() : "";
    if (!["save", "set_status", "remove"].includes(action)) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "action (save|set_status|remove) is required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    let path;
    let body;
    if (action === "save") {
      const prompt = typeof opts.prompt === "string" ? opts.prompt.trim() : "";
      if (!prompt) {
        return { state: "error", error: "invalid_arguments", detail: "prompt is required for save" };
      }
      path = "/automations/save";
      body = {
        prompt,
        ...(typeof opts.title === "string" && opts.title.trim() ? { title: opts.title.trim() } : {}),
        ...(typeof opts.automation_id === "string" && opts.automation_id.trim()
          ? { jawbone_id: opts.automation_id.trim() }
          : {}),
        ...(typeof opts.schedule === "string" && opts.schedule.trim()
          ? { schedule: opts.schedule.trim() }
          : {}),
        ...(typeof opts.is_enabled === "boolean" ? { is_enabled: opts.is_enabled } : {}),
      };
    } else if (action === "set_status") {
      const automationId = typeof opts.automation_id === "string" ? opts.automation_id.trim() : "";
      if (!automationId || typeof opts.is_enabled !== "boolean") {
        return {
          state: "error",
          error: "invalid_arguments",
          detail: "automation_id and boolean is_enabled are required",
        };
      }
      path = "/automations/set_status";
      body = { jawbone_id: automationId, is_enabled: opts.is_enabled };
    } else {
      const automationId = typeof opts.automation_id === "string" ? opts.automation_id.trim() : "";
      if (!automationId) {
        return { state: "error", error: "invalid_arguments", detail: "automation_id is required" };
      }
      path = "/automations/remove";
      body = { automation_id: automationId };
    }
    const res = await apiFetch(
      path,
      { method: "POST", headers: scoped.headers, body: JSON.stringify(body) },
      25000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", action, result: sanitizeControlPayload(res.json || {}) };
  }

  async function getUserSettings(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch("/settings/user", { method: "GET", headers: scoped.headers }, 20000);
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      account_id: scoped.accountId,
      settings: sanitizeControlPayload(res.json),
    };
  }

  async function setDefaultModel(opts = {}) {
    const modelSlug = typeof opts.model_slug === "string" ? opts.model_slug.trim() : "";
    if (!modelSlug) {
      return { state: "error", error: "invalid_arguments", detail: "model_slug is required" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const qs = encodeQuery({
      model_slug: modelSlug,
      thinking_effort: typeof opts.thinking_effort === "string" ? opts.thinking_effort.trim() : "",
    });
    const res = await apiFetch(
      `/settings/user_last_used_model_config?${qs}`,
      { method: "PATCH", headers: scoped.headers },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      model_slug: modelSlug,
      thinking_effort: opts.thinking_effort || null,
      result: sanitizeControlPayload(res.json || { success: true }),
    };
  }

  async function libraryList(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const qs = encodeQuery({
      parent_directory_id:
        typeof opts.parent_directory_id === "string" ? opts.parent_directory_id.trim() : "",
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
      include_files: opts.include_files === false ? "false" : "true",
    });
    const res = await apiFetch(
      `/files/library/nodes?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function libraryRecents(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const qs = encodeQuery({ limit });
    const res = await apiFetch(
      `/files/library/recents?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function librarySearch(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const query = typeof opts.query === "string" ? opts.query.trim() : "";
    if (opts.shared_only === true && query) {
      const qs = encodeQuery({ q: query, limit });
      const res = await apiFetch(
        `/files/library/shared/search?${qs}`,
        { method: "GET", headers: scoped.headers },
        20000
      );
      if (!res.ok || !res.json) return backendFailure(res);
      return {
        state: "ok",
        items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
        next_cursor: res.json.cursor || null,
      };
    }
    const body = {
      limit,
      cursor: typeof opts.cursor === "string" && opts.cursor.trim() ? opts.cursor.trim() : null,
      include_hidden_files: false,
      include_saved_entities: true,
      ...(query ? { query } : {}),
    };
    const res = await apiFetch(
      "/files/library",
      { method: "POST", headers: scoped.headers, body: JSON.stringify(body) },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function libraryGetFile(opts = {}) {
    const fileId = typeof opts.file_id === "string" ? opts.file_id.trim() : "";
    if (!fileId) return { state: "error", error: "invalid_arguments", detail: "file_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(fileId);
    let res = await apiFetch(`/files/library/files/${enc}`, { method: "GET", headers: scoped.headers }, 20000);
    if (!res.ok && (res.status === 403 || res.status === 404)) {
      res = await apiFetch(`/files/library/files/${enc}/node`, { method: "GET", headers: scoped.headers }, 20000);
    }
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      file_id: fileId,
      file: sanitizeControlPayload(res.json),
    };
  }

  async function libraryStorage(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch("/files/library/storage/usage", { method: "GET", headers: scoped.headers }, 20000);
    if (!res.ok || !res.json) return backendFailure(res);
    return { state: "ok", usage: sanitizeControlPayload(res.json) };
  }

  async function libraryMkdir(opts = {}) {
    const name = typeof opts.name === "string" ? opts.name.trim() : "";
    if (!name || name.length > 200) {
      return { state: "error", error: "invalid_arguments", detail: "name must be 1..=200 chars" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const body = {
      name,
      parent_directory_id:
        typeof opts.parent_directory_id === "string" && opts.parent_directory_id.trim()
          ? opts.parent_directory_id.trim()
          : null,
    };
    const res = await apiFetch(
      "/files/library/directories",
      { method: "POST", headers: scoped.headers, body: JSON.stringify(body) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", directory: sanitizeControlPayload(res.json || {}) };
  }

  async function libraryWriteInline(opts = {}) {
    const fileName = typeof opts.file_name === "string" ? opts.file_name.trim() : "";
    const content = typeof opts.content === "string" ? opts.content : "";
    if (!fileName || fileName.length > 200) {
      return { state: "error", error: "invalid_arguments", detail: "file_name must be 1..=200 chars" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const createKey =
      typeof opts.create_key === "string" && opts.create_key.trim()
        ? opts.create_key.trim()
        : (globalThis.crypto && typeof globalThis.crypto.randomUUID === "function"
            ? globalThis.crypto.randomUUID()
            : `inline-${Date.now()}`);
    const body = {
      content: content || "\n",
      file_name: fileName,
      create_key: createKey,
      directory_id:
        typeof opts.directory_id === "string" && opts.directory_id.trim()
          ? opts.directory_id.trim()
          : null,
      library_file_info: { library_artifact_type: "writing_block" },
    };
    const res = await apiFetch(
      "/files/library/files/inline-content",
      { method: "POST", headers: scoped.headers, body: JSON.stringify(body) },
      25000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", file: sanitizeControlPayload(res.json || {}) };
  }

  async function libraryRename(opts = {}) {
    const itemId = typeof opts.item_id === "string" ? opts.item_id.trim() : "";
    const kind = typeof opts.kind === "string" ? opts.kind.trim() : "";
    const name = typeof opts.name === "string" ? opts.name.trim() : "";
    if (!itemId || !["file", "directory"].includes(kind) || !name || name.length > 200) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "item_id, kind (file|directory), and name are required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(itemId);
    const path =
      kind === "directory" ? `/files/library/directories/${enc}` : `/files/library/files/${enc}`;
    const body = kind === "directory" ? { name } : { file_name: name };
    const res = await apiFetch(
      path,
      { method: "PATCH", headers: scoped.headers, body: JSON.stringify(body) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      item_id: itemId,
      kind,
      name,
      item: sanitizeControlPayload(res.json || {}),
    };
  }

  async function libraryMove(opts = {}) {
    const fileId = typeof opts.file_id === "string" ? opts.file_id.trim() : "";
    if (!fileId) return { state: "error", error: "invalid_arguments", detail: "file_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const directoryId =
      typeof opts.directory_id === "string" && opts.directory_id.trim()
        ? opts.directory_id.trim()
        : null;
    const res = await apiFetch(
      `/files/library/files/${encodeURIComponent(fileId)}/move`,
      { method: "PATCH", headers: scoped.headers, body: JSON.stringify({ directory_id: directoryId }) },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", file_id: fileId, directory_id: directoryId };
  }

  async function libraryTrash(opts = {}) {
    const itemId = typeof opts.item_id === "string" ? opts.item_id.trim() : "";
    const kind = typeof opts.kind === "string" ? opts.kind.trim() : "";
    if (!itemId || !["file", "directory"].includes(kind)) {
      return {
        state: "error",
        error: "invalid_arguments",
        detail: "item_id and kind (file|directory) are required",
      };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const enc = encodeURIComponent(itemId);
    const path =
      kind === "directory" ? `/files/library/directories/${enc}` : `/files/library/files/${enc}`;
    const res = await apiFetch(path, { method: "DELETE", headers: scoped.headers }, 20000);
    if (!res.ok) return backendFailure(res);
    return { state: "ok", item_id: itemId, kind, trashed: true };
  }

  async function libraryRestore(opts = {}) {
    const fileId = typeof opts.file_id === "string" ? opts.file_id.trim() : "";
    if (!fileId) return { state: "error", error: "invalid_arguments", detail: "file_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      `/files/library/files/${encodeURIComponent(fileId)}/restore`,
      { method: "POST", headers: scoped.headers },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", file_id: fileId, restored: true };
  }

  async function libraryFavorites(opts = {}) {
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || 25));
    const qs = encodeQuery({
      limit,
      cursor: typeof opts.cursor === "string" ? opts.cursor.trim() : "",
    });
    const res = await apiFetch(
      `/files/library/favorites?${qs}`,
      { method: "GET", headers: scoped.headers },
      20000
    );
    if (!res.ok || !res.json) return backendFailure(res);
    return {
      state: "ok",
      items: Array.isArray(res.json.items) ? sanitizeControlPayload(res.json.items) : [],
      next_cursor: res.json.cursor || null,
    };
  }

  async function libraryFavoriteAdd(opts = {}) {
    const fileId = typeof opts.file_id === "string" ? opts.file_id.trim() : "";
    if (!fileId) return { state: "error", error: "invalid_arguments", detail: "file_id is required" };
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      "/files/library/favorites",
      {
        method: "POST",
        headers: scoped.headers,
        body: JSON.stringify({ target_ref: { type: "library_file", library_file_id: fileId } }),
      },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return {
      state: "ok",
      file_id: fileId,
      favorite_id: res.json && res.json.favorite_id ? res.json.favorite_id : null,
    };
  }

  async function libraryFavoriteRemove(opts = {}) {
    const favoriteId = typeof opts.favorite_id === "string" ? opts.favorite_id.trim() : "";
    if (!favoriteId) {
      return { state: "error", error: "invalid_arguments", detail: "favorite_id is required" };
    }
    const scoped = await resolveScopedAccountHeaders(opts.account_id);
    if (scoped.error) return scoped.error;
    const res = await apiFetch(
      `/files/library/favorites/${encodeURIComponent(favoriteId)}`,
      { method: "DELETE", headers: scoped.headers },
      20000
    );
    if (!res.ok) return backendFailure(res);
    return { state: "ok", favorite_id: favoriteId, removed: true };
  }

  function acknowledgeAdmission(lane, token) {
    const turn = activeTurns.get(lane);
    if (!turn || turn.admissionToken !== token || turn.state !== "in_progress" ||
        turn.startup.signal.aborted || typeof turn.admissionAck !== "function") return false;
    return turn.admissionAck();
  }

  globalThis.__termuxChatGptDriver = {
    acknowledgeAdmission,
    status,
    listChats,
    readChat,
    renameChat,
    searchChats,
    updateChat,
    deleteChat,
    branchChat,
    listChatFiles,
    lockChat,
    listProjects: (opts = {}, expiresAt) => projectOperation(listProjects, opts, expiresAt),
    readProject: (opts = {}, expiresAt) => projectOperation(readProject, opts, expiresAt),
    createProject: (opts = {}, expiresAt) => projectOperation(createProject, opts, expiresAt, true),
    updateProject,
    deleteProject,
    projectMemberships,
    listProjectFiles,
    sendMessage,
    observeChat,
    stopGeneration,
    listConnectors,
    registerConnector,
    refreshConnector,
    deleteConnector,
    updateConnector,
    connectorActions,
    dotPrimary,
    dotGet,
    dotThreads,
    dotActivity,
    dotRuntime,
    dotStartThread,
    dotDm,
    dotRoomMessages,
    dotRoomSend,
    dotAutomationsList,
    dotAutomationManage,
    listMemories,
    deleteMemory,
    updateMemoryStatus,
    getInstructions,
    updateInstructions,
    listAutomations,
    manageAutomation,
    getUserSettings,
    setDefaultModel,
    libraryList,
    libraryRecents,
    librarySearch,
    libraryGetFile,
    libraryStorage,
    libraryMkdir,
    libraryWriteInline,
    libraryRename,
    libraryMove,
    libraryTrash,
    libraryRestore,
    libraryFavorites,
    libraryFavoriteAdd,
    libraryFavoriteRemove,
  };
  return { installed: true };
})();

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

  async function findAppHttpService() {
    let owner = cachedAppServicesOwner;
    if (!owner) {
      const wpReq = await findWebpackRequire();
      if (!wpReq?.m) return null;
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

  async function waitForAppHttpService(untilMs) {
    for (;;) {
      const service = await findAppHttpService();
      if (service) return service;
      const remaining = untilMs - Date.now();
      if (remaining <= 0) return null;
      await new Promise((r) => setTimeout(r, Math.min(150, remaining)));
    }
  }

  async function appHostFetch(path, options = {}, timeoutMs = 15000) {
    const endAt = Date.now() + timeoutMs;
    let service, requestId, request, result, reader, timer;
    const withDeadline = (promise, message) => {
      clearTimeout(timer);
      const remaining = endAt - Date.now();
      if (remaining <= 0) return Promise.reject(new Error(message));
      return Promise.race([
        promise,
        new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error(message)), remaining);
        }),
      ]);
    };
    try {
      service = await withDeadline(
        waitForAppHttpService(Math.min(endAt, Date.now() + 8000)),
        "app_host_fetch_timeout"
      );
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
      requestId = newUuid();
      request = service.fetch(requestId, init);
      result = await withDeadline(request, "app_host_fetch_timeout");
      if (result && typeof result === "object" && "response" in result) {
        const response = result.response;
        let text = "";
        if (response.body) {
          reader = response.body.getReader();
          text = await withDeadline(
            (async () => {
              const chunks = [];
              let bytes = 0;
              for (;;) {
                const part = await reader.read();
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
        const status = Number(response.status);
        const headers =
          typeof response.headers?.entries === "function"
            ? Array.from(response.headers.entries())
            : Array.isArray(response.headers)
              ? response.headers
              : [];
        const retry_after = extractRetryAfter(headers);
        return {
          ok: status >= 200 && status < 300,
          status,
          json,
          text: truncate(text, 4096),
          headers,
          ...(retry_after ? { retry_after } : {}),
        };
      }
      if (result && typeof result === "object" && result.responseType === "error") {
        const status = Number(result.responseStatus ?? result.status ?? 0);
        const retry_after = extractRetryAfter(result);
        return {
          ok: false,
          status,
          json: null,
          text: truncate(String(result.error || result.errorCode || "fetch_error"), 1024),
          ...(retry_after ? { retry_after } : {}),
        };
      }
      return {
        ok: false,
        status: 0,
        json: null,
        text: truncate(`unexpected_app_host_response: ${JSON.stringify(result)}`, 512),
      };
    } catch (err) {
      return {
        ok: false,
        status: 0,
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
  let cachedAccountId = null;
  let cachedAccountVerifiedAt = 0;
  const ACCOUNT_CACHE_TTL_MS = 10 * 60 * 1000;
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

  // Permit one full read refill; ordinary sequential pagination must not
  // fail solely because it exhausted the initial burst.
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
        text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()),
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
        if (limited) return limited;
        if (Date.now() < retryAfterUntil) {
          return {
            ok: false, status: 429, error: "backend_http_429", json: null,
            text: "Retry-After cooldown", retry_after: String(remainingRetryAfterSecs()),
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
      result = await appHostFetch(path, options, timeoutMs);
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

  function isVisibleAssistantMessage(msg) {
    const meta = msg.metadata;
    return msg.author?.role === "assistant" &&
      (!msg.recipient || msg.recipient === "all") &&
      !meta?.is_visually_hidden_from_conversation &&
      !meta?.is_visually_hidden_reasoning_group &&
      meta?.summary_type !== "raw_cot";
  }

  function canExposeReasoning(msg) {
    const role = msg?.author?.role;
    const meta = msg?.metadata;
    return Boolean(
      msg &&
      (role === "assistant" || role === "tool") &&
      (!msg.recipient || msg.recipient === "all") &&
      !meta?.is_visually_hidden_from_conversation &&
      !meta?.is_visually_hidden_reasoning_group &&
      meta?.summary_type !== "raw_cot" &&
      meta?.reasoning_recap_type !== "hide_all"
    );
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

  // All history, ancestry and original-operation recovery use the same
  // bounded selected-branch walk. A partial walk is never terminal evidence.
  function selectedBranch(conv, ancestor = null) {
    const mapping = conv?.mapping;
    const nodes = [];
    const seen = new Set();
    const messageIds = new Set();
    let nodeId = conv?.current_node;
    while (typeof nodeId === "string" && nodeId && nodes.length < 4096 && !seen.has(nodeId)) {
      const node = mapping?.[nodeId];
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

  function terminalMessage(msg) {
    if (msg?.author?.role !== "assistant" || msg.end_turn !== true || msg.metadata?.is_error === true) return null;
    const finish = msg.metadata?.finish_details;
    // Native AppHost recognizes this explicit interrupted/client_stopped marker.
    if (["finished_successfully", "finished_partial_completion"].includes(msg.status) &&
        finish?.type === "interrupted" && finish.reason === "client_stopped") return "stopped";
    if (msg.status !== "finished_successfully" || finish?.type === "interrupted") return null;
    return "settled";
  }

  function incompleteMessage(msg) {
    return msg?.metadata?.is_error === true ||
      (msg?.author?.role === "assistant"
        ? msg.status !== "finished_successfully" || msg.metadata?.finish_details?.type === "interrupted"
        : ["in_progress", "finished_partial_completion"].includes(msg?.status));
  }

  // One ordered evidence predicate for live completion and graph recovery.
  // Retain metadata only, never message content or private reasoning.
  function completionEvidence(msg) {
    return { terminal: terminalMessage(msg), incomplete: incompleteMessage(msg),
      hidden: !msg || msg.metadata?.is_visually_hidden_from_conversation === true,
      assistant: msg?.author?.role === "assistant" };
  }

  function consistentCompletion(evidence, nativeDone = false) {
    let index = -1;
    for (let i = 0; i < evidence.length; i++) {
      const e = evidence[i];
      if (index >= 0 && (!e.hidden || e.terminal)) return null;
      if (e.terminal) index = i;
      else if (e.incomplete) return null;
    }
    if (index >= 0) return { state: evidence[index].terminal, index };
    // Exact native done supplies end evidence even when the native
    // message omits end_turn. A recovered graph alone cannot do this.
    return nativeDone && evidence.some(e => e.assistant) ? { state: "settled", index } : null;
  }

  function segmentOutcome(nodes) {
    const proof = consistentCompletion(nodes.map(n => completionEvidence(n.message)));
    if (!proof) return null;
    const { state, index } = proof;
    const terminal = nodes[index];
    const text = state === "settled" && isVisibleAssistantMessage(terminal.message) &&
      !["analysis", "commentary"].includes(terminal.message.channel) &&
      terminal.message.content?.content_type === "text"
      ? extractRawPartsText(terminal.message) || "" : "";
    return { state, terminal, text: new TextEncoder().encode(text).byteLength <= MAX_FINAL_BYTES ? text : "" };
  }

  function originalSegment(conv, origin) {
    if (!origin?.user_message_id || !origin.parent_message_id) return null;
    const branch = selectedBranch(conv, origin.parent_message_id);
    if (!branch.reached) return null;
    const index = branch.nodes.findIndex(n => n.message?.id === origin.user_message_id && isPublicUser(n.message));
    // Only the submitted input bundle can precede its final user anchor.
    if (index < 1 || branch.nodes.slice(1, index + 1).some(({ message }) =>
      !["user", "developer"].includes(message?.author?.role) || incompleteMessage(message))) return null;
    const remaining = branch.nodes.slice(index + 1);
    const nextUser = remaining.findIndex(n => isPublicUser(n.message));
    const segment = nextUser < 0 ? remaining : remaining.slice(0, nextUser);
    const proof = segmentOutcome(segment);
    if (!proof) return null;
    return { ...proof, later: nextUser < 0 ? [] : remaining.slice(nextUser),
      // Only the graph's selected head is an authoritative current head.
      remote_head: nextUser < 0 ? conv.current_node : null };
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
    let backendError = null;
    let retryAfter = null;

    if (!loginReq) {
      const me = await apiFetch("/me");
      retryAfter = me.retry_after || null;
      if (me.ok && me.json) {
        authState = "authenticated";
        const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
        const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
        const verified = await resolveNativeAccount(null, true, me);
        account = {
          id: me.json.id || null,
          account_id: verified.id || null,
          name: me.json.name || null,
          plan: personalOrg?.title || null,
        };
      } else if (me.status === 401 || me.status === 403 || me.status === 432) {
        authState = "login_required";
      } else {
        backendError = `${me.error || `backend_http_${me.status}`}: ${truncate(me.text, 200)}`;
      }

      if (authState === "authenticated" && !opts.account_only) {
        const mRes = await apiFetch("/models");
        if (mRes.ok && mRes.json && Array.isArray(mRes.json.models)) {
          models = mRes.json.models.map((m) => ({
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
          }));
        }
      }
    }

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

  async function resolveNativeAccount(expected = null, force = false, meResponse = null) {
    if (!force && cachedAccountId && Date.now() - cachedAccountVerifiedAt < ACCOUNT_CACHE_TTL_MS &&
        (!expected || expected === cachedAccountId)) return { id: cachedAccountId };
    const me = meResponse ?? await apiFetch("/me");
    if (!me.ok || !me.json) {
      cachedAccountId = null;
      cachedAccountVerifiedAt = 0;
      return backendFailure(me);
    }
    const orgs = Array.isArray(me.json.orgs?.data) ? me.json.orgs.data : [];
    let id = me.json.account_id || (orgs.length === 1 ? orgs[0]?.id : null);
    if (!id && me.json.id) id = await verifiedNativeAccountForUser(me.json.id);
    if (!id || (expected && expected !== id && expected !== me.json.id)) {
      cachedAccountId = null;
      cachedAccountVerifiedAt = 0;
      return { error: id ? "pinned_account_mismatch" : "pinned_account_unavailable",
        detail: "native ChatGPT account identity could not be verified" };
    }
    cachedAccountId = id;
    cachedAccountVerifiedAt = Date.now();
    return { id };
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
    const account = opts.verify_account ? await resolveNativeAccount(opts.expected_account_id || null) : null;
    if (account && !account.id) return { ...account, state: "error" };
    const accountId = account?.id || null;
    const res = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, accountId ? accountScope(accountId) : undefined);
    if (!res.ok || !res.json) return backendFailure(res);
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

  async function listProjects(opts = {}) {
    const limit = Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT));
    const cursor = opts.cursor ? `&cursor=${encodeURIComponent(opts.cursor)}` : "";
    const res = await apiFetch(`/gizmos/snorlax/sidebar?conversations_per_gizmo=0${cursor}`);
    if (!res.ok || !res.json) {
      return backendFailure(res);
    }
    if (!Array.isArray(res.json.items) ||
        (res.json.cursor != null && typeof res.json.cursor !== "string")) {
      return { state: "error", error: "project_list_invalid", detail: "invalid project page" };
    }
    const projects = res.json.items.slice(0, limit).map((item) => {
      const g = (item.gizmo && item.gizmo.gizmo) || item.gizmo || item;
      return {
        id: g.id || null,
        name: (g.display && g.display.name) || g.name || "",
        updated_at: g.updated_at || null,
      };
    });
    return { state: "ok", projects, next_cursor: res.json.cursor || null };
  }

  async function readProject(opts = {}) {
    const { project_id } = opts;
    if (!project_id) {
      return { state: "error", error: "project_id_required", detail: "project_id is required" };
    }
    if (opts.metadata_only) {
      const res = await apiFetch(`/gizmos/${encodeURIComponent(project_id)}`);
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
      `/gizmos/${encodeURIComponent(project_id)}/conversations?limit=${Math.max(1, Math.min(100, Number(opts.limit) || DEFAULT_LIMIT))}${cursor}`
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
    const payload = {
      name,
      instructions: typeof opts.instructions === "string" ? opts.instructions : "",
      ...(typeof opts.memory_scope === "string" && opts.memory_scope.trim()
        ? { memory_scope: opts.memory_scope.trim() }
        : {}),
    };
    const res = await apiFetch("/projects", {
      method: "POST",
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
      state: "ok",
      project_id: g.id || null,
      name: (g.display && g.display.name) || g.name || name,
      memory_scope: g.memory_scope || null,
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
      user_message_id: turn.admissionGranted || turn.state === "rejected" ? turn.userMessageId : null,
      parent_message_id: turn.admissionGranted || turn.state === "rejected" ? turn.parentMessageId : null,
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
    const head = res.json.mapping?.[res.json.current_node];
    if (!head || ["in_progress", "finished_partial_completion"].includes(head.message?.status) &&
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
      const fields = ["chat_id", "account_id", "project_id", "user_message_id", "parent_message_id"];
      if (local && fields.some(key => opts[key] !== undefined && (key === "project_id" || opts[key] !== null) && opts[key] !== local[key])) {
        return { state: "unknown", lane_id: laneId, error: "dispatch_identity_changed" };
      }
      if (turn && (turn.state !== "unknown" || opts.local_only)) return local;
      if (opts.local_only) return { state: "not_found", lane_id: laneId, chat_id: chatId };
      const controlAnchor = opts.control_user_message_id;
      if (!local && controlAnchor && opts.user_message_id && opts.user_message_id !== controlAnchor) {
        return { state: "unknown", lane_id: laneId, error: "dispatch_identity_changed" };
      }
      const origin = local || { ...opts, user_message_id: controlAnchor || opts.user_message_id };
      if (!origin.chat_id || !origin.account_id || !origin.user_message_id || !origin.parent_message_id ||
          !Object.prototype.hasOwnProperty.call(origin, "project_id") || (turn && !turn.admissionGranted)) {
        return local || { state: "not_found", lane_id: laneId, chat_id: chatId };
      }
      const account = await resolveNativeAccount(origin.account_id);
      const unknown = (error, retry_after) => ({ ...local, state: "unknown", lane_id: laneId, chat_id: origin.chat_id,
        error, ...(retry_after ? { retry_after } : {}) });
      if (account.id !== origin.account_id) return unknown(account.error || "pinned_account_mismatch", account.retry_after);
      const rd = await readyGraph(origin.chat_id, account.id);
      if (turn && isTerminalTurn(turn)) return turnSnapshot(turn);
      if (rd.state !== "ready" || (rd.graph.gizmo_id || null) !== (origin.project_id || null) ||
          (rd.graph.conversation_id && rd.graph.conversation_id !== origin.chat_id) ||
          [...activeTurns.values()].some(t => t !== turn && t.chatId === origin.chat_id && !isTerminalTurn(t))) {
        return unknown(rd.error || "response_pending_unknown", rd.retry_after);
      }
      const proof = originalSegment(rd.graph, origin);
      if (!proof) return unknown("response_pending_unknown");
      const result = { state: proof.state, lane_id: laneId, chat_id: origin.chat_id,
        account_id: account.id, project_id: origin.project_id || null,
        user_message_id: origin.user_message_id, parent_message_id: origin.parent_message_id,
        remote_head: proof.remote_head, message_id: proof.terminal.message.id,
        generating: false, assistant_text: proof.text, output_unavailable: !proof.text };
      if (turn) {
        turn.items.clear();
        if (proof.text) turn.items.set("answer:recovered", { id: "answer:recovered", kind: "answer", text: proof.text, committed: true });
        turn.messageId = result.message_id;
        turn.remoteHead = proof.remote_head;
        turn.finish(proof.state);
        return turnSnapshot(turn);
      }
      return result;
    }
    if (!chatId) return { state: "unknown", error: "chat_id_required" };
    const local = [...activeTurns.values()].filter(t => t.chatId === chatId && !isTerminalTurn(t));
    if (local.some(t => t.state === "in_progress")) return { state: "busy", chat_id: chatId, generating: true };
    if (local.length) return { state: "unknown", chat_id: chatId, error: "response_pending_unknown" };
    if (opts.local_only) return { state: "not_found", chat_id: chatId };
    const account = await resolveNativeAccount(opts.account_id || null);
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
      if (activeTurns.get(turn.laneId) === turn && !isTerminalTurn(turn)) turn.stopRequest = null;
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
          return preErr({
            state: "error",
            error: "generation_already_active",
            detail: "conversation already has an active response (cannot send to the currently generating chat; omit chat_id for a new chat or target a different chat_id)",
            lane_id: sameChat.laneId,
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
    let resolveDone;
    const donePromise = new Promise(resolve => { resolveDone = resolve; });
    turn = {
      dispatched: false,
      laneId, chatId, admissionToken,
      startedAt: new Date().toISOString(),
      requestId: null, conduitToken: null,
      projectId: null, model: null, accountId: null,
      userMessageId: null, parentMessageId: null,
      state: "in_progress", stopRequest: null, error: null,
      startup: new AbortController(),
      admissionAck: null, admissionGranted: false,
      messageId: null,
      items: new Map(), donePromise,
      finish: (state, error = null) => {
        if (isTerminalTurn(turn)) return;
        turn.state = state;
        turn.error = error;
        resolveDone();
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
    const client = await ensureCompletionClient(shouldWaitForBoot ? 30000 : 0);
    if (!client) {
      return preErr({
        state: "error",
        error: "completion_client_unavailable",
        detail: "in-app CompletionClient not initialized yet",
      });
    }

    const expectedAccountId = typeof opts.expected_account_id === "string" && opts.expected_account_id.trim() || null;
    const resolved = await resolveNativeAccount(expectedAccountId, !candidate && (opts.verify_identity === true || !!expectedAccountId));
    if (!resolved.id) return preErr(resolved);
    const dispatchAccountId = resolved.id;

    let projectId =
      typeof opts.project_id === "string" && opts.project_id.trim() ? opts.project_id.trim() : null;
    let parentMessageId = candidate ? candidate.parent_message_id : newUuid();
    let missedRemoteSyncText = "";
    let syncedRemoteNode = null;

    // Resolve the live server `current_node` on continuations so turns sent from
    // ChatGPT Web/Mobile App between Codex TUI turns are never forked/orphaned,
    // and surface any missed remote turns as a concise opening commentary block.
    if (chatId) {
      const expectedHead =
        typeof opts.expected_head === "string" && opts.expected_head.trim()
          ? opts.expected_head.trim()
          : null;
      const convRes = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, accountScope(dispatchAccountId));
      if (!convRes.ok || !convRes.json) {
        return preErr({
          ...backendFailure(convRes),
          detail: convRes.text || "failed to load target conversation",
        });
      }
      const remoteNode =
        typeof convRes.json.current_node === "string" && convRes.json.current_node
          ? convRes.json.current_node
          : null;
      if (!remoteNode || (convRes.json.conversation_id && convRes.json.conversation_id !== chatId)) {
        return preErr({
          state: "error",
          error: "remote_head_unavailable",
          detail: "target conversation current_node is missing",
          chat_id: chatId,
        });
      }
      const headMessage = convRes.json.mapping?.[remoteNode]?.message;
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
      if ((opts.strict_project || candidate || (expectedAccountId && projectId)) &&
          (convRes.json.gizmo_id || null) !== projectId) {
        return preErr({ state: "error", error: "pinned_project_mismatch", detail: "target conversation belongs to a different project" });
      }
      if (!convRes.json.mapping?.[remoteNode]) {
        return preErr({ error: "remote_head_unavailable", detail: "selected conversation head is absent from its graph" });
      }
      if (!candidate) {
        parentMessageId = remoteNode;
        if (!projectId && typeof convRes.json.gizmo_id === "string" && convRes.json.gizmo_id) {
          projectId = convRes.json.gizmo_id;
        }
      } else {
        let later;
        if (candidate.previous_origin && parentMessageId === candidate.previous_origin.user_message_id) {
          const original = originalSegment(convRes.json, candidate.previous_origin);
          if (!original) {
            return preErr({ error: "native_reconciliation_required", detail: "original operation is not confirmed" });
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

    const modelSlug =
      typeof opts.model === "string" && opts.model.trim() ? opts.model.trim() : "auto";
    const rawEffort =
      typeof opts.reasoning_effort === "string" && opts.reasoning_effort.trim()
        ? opts.reasoning_effort.trim()
        : null;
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
      accountId: dispatchAccountId, projectId, model: modelSlug, parentMessageId,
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
      return new Promise((resolve, reject) => {
        const cleanup = () => {
          clearTimeout(timer);
          turn.startup.signal.removeEventListener("abort", abort);
          turn.admissionAck = null;
        };
        const refuse = (code, detail) => {
          cleanup();
          turn.finish("rejected", { code, detail });
          reject(new Error(detail));
        };
        const abort = () => refuse("chatgpt_generation_stopped", "stopped before native admission");
        const timer = setTimeout(() => refuse("dispatch_admission_timeout", "native admission timed out before ACK"), 15000);
        turn.startup.signal.addEventListener("abort", abort, { once: true });
        turn.admissionAck = () => {
          cleanup();
          turn.admissionGranted = true;
          resolve();
          if (!chatId && turn.chatId) emitIdentity({ kind: "conversation_identity", chat_id: turn.chatId });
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

    const preserveText = opts.preserve_text === true;
    const utf8Bytes = (str) => new TextEncoder().encode(str).byteLength;
    const latestAnswers = new Map(); // msgKey -> { id, msgKey, text }
    const messageEvidence = new Map(); // message ID -> ordered, latest native outcome evidence
    const joinedAnswer = (liveOnly = false) => Array.from(new Set(
      Array.from(latestAnswers.values()).filter((a) => !liveOnly || a.visibleFinal).map((a) => a.text)
    )).join("\n\n");
    let lastLiveAnswer = "";
    const publishAnswerSnapshot = () => {
      if (preserveText || opts.push_events !== true) return;
      const joined = joinedAnswer(true);
      const text = utf8Bytes(joined) <= MAX_FINAL_BYTES ? joined : "";
      if (text === lastLiveAnswer) return;
      lastLiveAnswer = text;
      emitStream(text ? {
        kind: "item_upsert", item_id: "answer:live", item_kind: "answer",
        text, committed: false, streamable: true,
      } : { kind: "item_remove", item_id: "answer:live" });
    };
    const removeAnswer = (key) => {
      if (latestAnswers.delete(key) && lastLiveAnswer) publishAnswerSnapshot();
    };
    const releasedCommentary = new Set();

    const publishProgress = (item) =>
      emitStream({
        kind: "item_upsert",
        item_id: item.id,
        item_kind: item.kind,
        text: item.text,
        committed: item.committed,
        streamable: Boolean(item.streamable),
      });

    const removeDraft = (item) => {
      if (!item || item.committed) return;
      if (item.streamable) {
        item.committed = true;
        if (item.kind === "reasoning_summary") noteCommittedReasoning(item.text);
        publishProgress(item);
      } else {
        turn.items.delete(item.id);
        emitStream({ kind: "item_remove", item_id: item.id });
      }
    };

    const upsertProgressItem = (itemId, itemKind, rawText, committed, eligible = false) => {
      const text = truncate(rawText);
      const existing = turn.items.get(itemId);
      if (existing?.committed) return;
      if (!text) {
        removeDraft(existing);
        return;
      }
      if (itemKind === "reasoning_summary" && !existing && isDuplicateReasoning(text)) return;
      if (itemKind === "commentary" && committed) {
        const norm = text.trim();
        if (!norm || releasedCommentary.has(norm)) {
          removeDraft(existing);
          return;
        }
        releasedCommentary.add(norm);
      }
      const extendsPrior = existing?.kind === itemKind && text.startsWith(existing.text);
      if (existing?.streamable && (!extendsPrior || (!eligible && !committed))) {
        removeDraft(existing);
        return;
      }
      const streamable = Boolean(
        itemKind === "reasoning_summary" &&
          (existing?.streamable || (!committed && eligible && extendsPrior && text.length > existing.text.length))
      );
      if (existing && existing.kind === itemKind && existing.text === text && !committed && existing.streamable === streamable) {
        return;
      }
      const item = { id: itemId, kind: itemKind, text, committed: Boolean(committed), streamable };
      turn.items.set(itemId, item);
      if (committed && itemKind === "reasoning_summary") noteCommittedReasoning(text);
      publishProgress(item);
    };

    const isMessageCommitted = (msg) =>
      Boolean((typeof msg.status === "string" && msg.status !== "in_progress") || msg.end_turn === true);

    const recordMessage = (msg) => {
      if (!msg || typeof msg !== "object" || isTerminalTurn(turn)) return;
      const id = typeof msg.id === "string" && msg.id ? msg.id : null;
      if (!id || (!messageEvidence.has(id) && messageEvidence.size >= 4096)) {
        messageEvidence.set(null, { incomplete: true });
      } else {
        const evidence = completionEvidence(msg);
        const previous = messageEvidence.get(id);
        // Changed completion evidence can finish a resumed message after
        // intervening commentary. Repeated evidence cannot reorder it.
        if (!previous || previous.terminal !== evidence.terminal ||
            previous.incomplete !== evidence.incomplete || previous.hidden !== evidence.hidden ||
            previous.assistant !== evidence.assistant) {
          messageEvidence.delete(id);
          messageEvidence.set(id, evidence);
        }
      }
      const content = msg.content;
      const contentType = content?.content_type;
      const msgKey = String(msg.id || turn.messageId || `anon_${turn.items.size}`);
      const msgCommitted = isMessageCommitted(msg);

      const mcpProgress = extractMcpProgressLabel(msg);
      if (mcpProgress) {
        removeAnswer(msgKey);
        if (msg.author?.role === "assistant" || msgCommitted) {
          upsertProgressItem(`mcp:${msgKey}`, "reasoning_summary", mcpProgress, msgCommitted, true);
        }
        return;
      }

      if (contentType === "thoughts") {
        removeAnswer(msgKey);
        if (!canExposeReasoning(msg)) return;
        let emittedThought = false;
        if (Array.isArray(content.thoughts)) {
          const len = content.thoughts.length;
          for (const item of turn.items.values()) {
            if (item.id.startsWith(`thought:${msgKey}:`) && Number(item.id.split(":").pop()) > len) {
              removeDraft(item);
            }
          }
          for (let i = 0; i < len; i++) {
            const entry = content.thoughts[i];
            const formatted = formatThoughtEntry(entry);
            if (!formatted) {
              removeDraft(turn.items.get(`thought:${msgKey}:${i + 1}`));
              continue;
            }
            emittedThought = true;
            const thoughtCommitted = Boolean(i + 1 < len || entry?.finished === true || msgCommitted);
            upsertProgressItem(`thought:${msgKey}:${i + 1}`, "reasoning_summary", formatted, thoughtCommitted, true);
          }
        } else {
          const direct = formatThoughtEntry({ summary: content.summary, content: content.content, chunks: content.chunks });
          const fallback = direct || (extractRawPartsText(msg) || "").trim();
          if (fallback) {
            emittedThought = true;
            upsertProgressItem(`thought:${msgKey}`, "reasoning_summary", fallback, msgCommitted, true);
          }
        }
        if (!emittedThought) {
          const titles = extractVisibleReasoningTitles(msg);
          for (let i = 0; i < titles.length; i++) {
            upsertProgressItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], Boolean(i + 1 < titles.length || msgCommitted), true);
          }
        }
        return;
      }

      if (contentType === "reasoning_recap") {
        removeAnswer(msgKey);
        if (!canExposeReasoning(msg)) return;
        const recap = typeof content.content === "string" ? content.content : extractRawPartsText(msg);
        if (typeof recap === "string" && recap.trim()) {
          upsertProgressItem(`recap:${msgKey}`, "reasoning_summary", recap.trim(), msgCommitted, true);
        }
        return;
      }

      if (msg.channel === "analysis") {
        removeAnswer(msgKey);
        if (!canExposeReasoning(msg) || msg.author?.role !== "assistant") return;
        const analysisText = extractRawPartsText(msg);
        if (analysisText && analysisText.trim()) {
          upsertProgressItem(`analysis:${msgKey}`, "reasoning_summary", analysisText.trim(), msgCommitted, true);
        }
        return;
      }

      if (canExposeReasoning(msg)) {
        const titles = extractVisibleReasoningTitles(msg);
        for (let i = 0; i < titles.length; i++) {
          upsertProgressItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], Boolean(i + 1 < titles.length || msgCommitted), true);
        }
      }

      if (!isVisibleAssistantMessage(msg)) {
        removeAnswer(msgKey);
        return;
      }
      const raw = extractRawPartsText(msg);
      if (raw === null || !raw.trim()) {
        removeAnswer(msgKey);
        return;
      }
      const isCommentary =
        msg.channel === "commentary" ||
        msg.metadata?.is_thinking_preamble_message === true ||
        msg.status === "finished_partial_completion" ||
        (msg.status === "finished_successfully" && msg.end_turn === false);
      if (isCommentary) {
        removeAnswer(msgKey);
        upsertProgressItem(`commentary:${msgKey}`, "commentary", raw, msgCommitted, false);
        return;
      }
      // Publish revisable visible snapshots; remote settlement remains authoritative.
      latestAnswers.set(msgKey, {
        id: `answer:${msgKey}`, msgKey, text: raw,
        visibleFinal: msg.channel === "final" || msgCommitted,
      });
      if (!msgCommitted || lastLiveAnswer) publishAnswerSnapshot();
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
        const cid = ev?.update?.conversationId || ev?.payload?.conversation_id;
        const msg = ev?.update?.type === "message" ? ev.update.message : ev?.payload?.message;
        handleStreamPayload(cid, msg, ev?.isInputMessage === true);
      },
      onUpdate: (update) => {
        if (isTerminalTurn(turn) || !update || typeof update !== "object") return;
        if (update === decodedUpdate) { decodedUpdate = null; return; }
        decodedUpdate = null;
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
      for (const item of Array.from(turn.items.values())) {
        if (!item.committed && item.kind !== "answer") {
          item.committed = true;
          if (item.kind === "reasoning_summary") noteCommittedReasoning(item.text);
          publishProgress(item);
        }
      }
      const rawAnswers = Array.from(latestAnswers.values()).filter((a) => a.text && a.text.trim());
      let finalAnswerItems = [];
      if (rawAnswers.length > 0) {
        if (preserveText) {
          const totalBytes = rawAnswers.reduce((sum, a) => sum + utf8Bytes(a.text), 0);
          if (totalBytes > MAX_FINAL_BYTES) {
            turn.error = { code: "native_content_bound", detail: "final answer exceeds 1 MiB UTF-8 limit" };
          } else {
            finalAnswerItems = rawAnswers.map((a) => ({ id: a.id, kind: "answer", text: a.text, committed: true }));
            turn.messageId = rawAnswers[rawAnswers.length - 1].msgKey;
          }
        } else {
          const joined = joinedAnswer();
          const lastKey = rawAnswers[rawAnswers.length - 1].msgKey;
          if (utf8Bytes(joined) > MAX_FINAL_BYTES) {
            turn.error = { code: "native_content_bound", detail: "final answer exceeds 1 MiB UTF-8 limit" };
          } else {
            finalAnswerItems = [{ id: rawAnswers[0].id, kind: "answer", text: joined, committed: true }];
            turn.messageId = lastKey;
          }
        }
      }
      for (const ans of finalAnswerItems) {
        turn.items.set(ans.id, ans);
        emitStream({
          kind: "item_upsert",
          item_id: ans.id,
          item_kind: "answer",
          text: ans.text,
          committed: true,
          streamable: false,
        });
      }

    };

    const rejectTurn = (error) => {
      turn.finish("rejected", error);
      return turnSnapshot(turn);
    };
    const stopBeforeDispatch = () => turn.state === "rejected";
    const transportFailure = (err) => {
      if (isTerminalTurn(turn) || turn.error?.code === "native_chat_changed") return;
      const code = err?.errorCode || (err?.responseStatus ? `backend_http_${err.responseStatus}` : "completion_stream_error");
      const retry_after = noteRetryAfter(err, err?.responseStatus === 429 || code === "backend_http_429");
      if (turn.state === "unknown" && turn.error && !err?.errorCode && !err?.responseStatus) return;
      turn.finish("unknown", { code: String(code),
        detail: truncate(String(err?.error || err?.message || "completion transport outcome unknown"), 512),
        ...(retry_after ? { retry_after } : {}) });
    };
    try {
      if (stopBeforeDispatch()) return turnSnapshot(turn);
      if (missedRemoteSyncText && syncedRemoteNode) {
        upsertProgressItem(`sync:${chatId}:${syncedRemoteNode}`, "commentary", missedRemoteSyncText, true);
      }
      const limited = await sendBudget.acquire(stopBeforeDispatch);
      if (stopBeforeDispatch()) return turnSnapshot(turn);
      if (limited) return rejectTurn({ code: limited.error, detail: limited.text, retry_after: limited.retry_after });
      if (Date.now() < retryAfterUntil) {
        return rejectTurn({ code: "backend_http_429", detail: "Retry-After cooldown",
          retry_after: String(remainingRetryAfterSecs()) });
      }
      turn.dispatched = true;
      const handle = await client.startCompletionStream({
        request: requestPayload,
        expectedAccountId: dispatchAccountId,
        beforeFirstDispatch,
        startupSignal: turn.startup.signal,
        turnTraceId: newUuid(),
        ...observeCompletion,
        onEarlyStreamHandoff: cid => handleStreamPayload(cid, null, false),
        onComplete: (result) => {
          if (isTerminalTurn(turn) || turn.error?.code === "native_chat_changed") return;
          const exactEnd = turn.admissionGranted && result?.reason === "done" && turn.chatId;
          const proof = exactEnd && consistentCompletion([...messageEvidence.values()], true);
          if (!proof) {
            turn.finish("unknown", turn.error || { code: "completion_outcome_unknown", detail: "native completion lacks consistent terminal evidence" });
            return;
          }
          if (proof.state === "stopped") {
            turn.finish("stopped");
            return;
          }
          turn.error = null;
          observeUsage(result?.usage);
          settleItems();
          turn.finish("settled", turn.error);
        },
        onError: transportFailure,
        onRecoverableError: err => { activity(); noteRetryAfter(err, err?.responseStatus === 429); },
        // These are native transport observations, including recoverable
        // closure. Only the final onError/onComplete determines our result.
        onPrematureTermination: activity,
        onTransportClose: activity,
      });
      if (handle && typeof handle === "object") {
        turn.requestId = handle.streamRequestId || null;
        turn.conduitToken = handle.prepareResponse?.conduit_token || null;
        if (turn.stopRequest === "requested") await stopSingleTurn(turn, client);
      }
    } catch (err) {
      // The qualified native startup checks throw this exact signal reason
      // before initial fetch. A generic transport error is not such proof.
      if (!turn.admissionGranted && turn.startup.signal.aborted && err === turn.startup.signal.reason) {
        rejectTurn({ code: "chatgpt_generation_stopped", detail: "native startup cancelled before admission" });
      } else {
        transportFailure(err);
      }
    }

    const waitMs = Math.max(0, Math.min(300000, Number(opts.wait_ms ?? 30000)));
    if (opts.push_events) {
      await turn.donePromise;
    } else if (waitMs > 0 && turn.state === "in_progress") {
      let timer;
      try {
        await Promise.race([
          turn.donePromise,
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

  function acknowledgeAdmission(lane, token) {
    const turn = activeTurns.get(lane);
    if (!turn || turn.admissionToken !== token || turn.state !== "in_progress" ||
        turn.startup.signal.aborted || typeof turn.admissionAck !== "function") return false;
    turn.admissionAck();
    return true;
  }

  globalThis.__termuxChatGptDriver = {
    acknowledgeAdmission,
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

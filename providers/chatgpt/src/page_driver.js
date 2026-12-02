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

  function extractLinearMessages(conv) {
    const mapping = conv && conv.mapping ? conv.mapping : {};
    const chain = [];
    let nodeId = conv && conv.current_node ? conv.current_node : null;
    const seen = new Set();
    while (nodeId && mapping[nodeId] && !seen.has(nodeId)) {
      seen.add(nodeId);
      const node = mapping[nodeId];
      if (node.message) {
        const extracted = extractTextFromMessage(node.message);
        if (extracted && (extracted.role === "user" || extracted.role === "assistant")) {
          chain.push({ ...extracted, id: extracted.id || nodeId });
        }
      }
      nodeId = node.parent || null;
    }
    chain.reverse();
    return chain;
  }

  function extractMissedRemoteTurns(conv, afterNodeId) {
    const mapping = conv && conv.mapping ? conv.mapping : {};
    let nodeId = conv && conv.current_node ? conv.current_node : null;
    if (!nodeId || !afterNodeId) return { reached: false, visible: [] };
    if (nodeId === afterNodeId) return { reached: true, visible: [] };
    const chain = [];
    const seen = new Set();
    let reached = false;
    while (nodeId && mapping[nodeId] && !seen.has(nodeId)) {
      if (nodeId === afterNodeId) {
        reached = true;
        break;
      }
      seen.add(nodeId);
      const node = mapping[nodeId];
      if (node.message) {
        const extracted = extractTextFromMessage(node.message);
        if (extracted && (extracted.role === "user" || extracted.role === "assistant")) {
          chain.push({ ...extracted, id: extracted.id || nodeId });
        }
      }
      nodeId = node.parent || null;
    }
    if (!reached) return { reached: false, visible: [] };
    chain.reverse();
    return { reached: true, visible: chain };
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
        cachedAccountId = personalOrg?.id || me.json.account_id || null;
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

  async function readChat(opts = {}) {
    const tracked = findTrackedTurn({ laneId: opts.lane_id, chatId: opts.chat_id });
    const chatId = opts.chat_id || (tracked && tracked.chatId) || currentChatIdFromUrl();
    if (!chatId) {
      return { state: "error", error: "chat_id_required", detail: "no chat_id provided or active" };
    }
    const res = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`);
    if (!res.ok || !res.json) return backendFailure(res);
    let messages = extractLinearMessages(res.json);
    const userTurnCount = messages.filter((message) => message.role === "user").length;
    const limit = Math.max(1, Math.min(200, Number(opts.limit) || 50));
    if (messages.length > limit) {
      messages = messages.slice(messages.length - limit);
    }
    let accountId = cachedAccountId || null;
    if (opts.verify_account && !accountId) {
      const me = await apiFetch("/me");
      if (me.ok && me.json) {
        const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
        const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
        accountId = personalOrg?.id || me.json.account_id || me.json.id || null;
        if (accountId) {
          cachedAccountId = accountId;
          cachedAccountVerifiedAt = Date.now();
        }
      }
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

    if (opts.handoff_user_id) {
      const chatId = requestedChatId || matchedTurn?.chatId;
      if (!chatId || matchedTurn?.generating) return { state: "unknown", chat_id: chatId };
      const accountId = opts.expected_account_id;
      const response = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`, {
        headers: { "X-OpenAI-Expected-Account-Id": accountId },
      });
      const graph = response.json;
      if (!response.ok || (graph?.gizmo_id || null) !== (opts.project_id || null)) {
        return { state: "unknown", chat_id: chatId };
      }
      const head = graph?.current_node;
      let node = head;
      let terminal = false;
      const visited = new Set();
      while (node && visited.size < 512 && !visited.has(node)) {
        visited.add(node);
        const entry = graph?.mapping?.[node];
        if (!entry) break;
        const msg = entry.message;
        if (msg?.author?.role === "user") {
          if (node !== opts.handoff_user_id || !terminal) break;
          return { state: "settled", lane_id: requestedLaneId, chat_id: chatId, remote_head: head };
        }
        if (msg?.status === "in_progress") break;
        if (msg?.author?.role === "assistant" && msg.status === "finished_successfully"
            && msg.end_turn === true) terminal = true;
        node = entry.parent;
      }
      return { state: "unknown", chat_id: chatId };
    }

    if (opts.local_only && !matchedTurn) {
      return { state: "not_found", generating: false };
    }
    if (requestedLaneId && !matchedTurn) {
      return {
        state: "not_found",
        lane_id: requestedLaneId,
        ...(requestedChatId ? { chat_id: requestedChatId } : {}),
        generating: false,
      };
    }
    if (matchedTurn && matchedTurn.generating) {
      return {
        state: "in_progress",
        lane_id: matchedTurn.laneId,
        chat_id: matchedTurn.chatId || requestedChatId,
        generating: true,
        message_id: matchedTurn.messageId,
        assistant_text: "",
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
      };
    }

    if (opts.local_only) {
      return { state: matchedTurn.stopped ? "stopped" : "settled", lane_id: matchedTurn.laneId,
        chat_id: matchedTurn.chatId, generating: false, message_id: matchedTurn.messageId,
        assistant_text: matchedTurn.assistantText };
    }

    const chatId = requestedChatId || (matchedTurn && matchedTurn.chatId) || currentChatIdFromUrl();
    if (!chatId) {
      return {
        state: "unknown",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        chat_id: null,
        generating: false,
      };
    }

    // Check server-side stream_status so remote mobile/web turns on this chat_id
    // are observed as in_progress before any automated wake-up or report injection.
    const ssRes = await apiFetch(
      `/conversation/${encodeURIComponent(chatId)}/stream_status`,
      { method: "GET" },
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
    const SETTLED_STREAM_STATUSES = new Set(["COMPLETE", "IDLE", "NOT_STREAMING", "NONE"]);
    if (!SETTLED_STREAM_STATUSES.has(remoteStreamStatus)) {
      return {
        state: "unknown",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        error: "stream_status_unknown",
        detail: `unrecognized remote stream_status '${remoteStreamStatus}'`,
        remote_stream_status: remoteStreamStatus,
        chat_id: chatId,
        generating: false,
      };
    }

    const rd = await readChat({ chat_id: chatId, limit: 10 });
    if (rd.state !== "ok") {
      return {
        state: "error",
        ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
        error: rd.error || "chat_read_failed",
        detail: rd.detail || "failed to read conversation",
        ...(rd.retry_after ? { retry_after: rd.retry_after } : {}),
        chat_id: chatId,
        generating: false,
      };
    }
    const lastA = Array.isArray(rd.messages)
      ? [...rd.messages].reverse().find((m) => m.role === "assistant")
      : null;
    return {
      state: "settled",
      ...(matchedTurn ? { lane_id: matchedTurn.laneId } : {}),
      chat_id: chatId,
      generating: false,
      ...(remoteStreamStatus ? { remote_stream_status: remoteStreamStatus } : {}),
      message_id: (lastA && lastA.id) || (matchedTurn && matchedTurn.messageId) || null,
      assistant_text: (lastA && lastA.text) || (matchedTurn && matchedTurn.assistantText) || "",
    };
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

  async function sendMessage(opts = {}) {
    const preErr = (obj) => ({ executed: false, ...obj });
    const candidate = opts.native_candidate || null;
    if (isLoginRequired()) {
      return preErr({ state: "error", error: "login_required", detail: "ChatGPT account login required" });
    }
    const prompt = typeof opts.prompt === "string" ? opts.prompt : "";
    if (!candidate && !prompt.trim()) {
      return preErr({ state: "error", error: "prompt_required", detail: "non-empty prompt required" });
    }

    let chatId = typeof opts.chat_id === "string" && opts.chat_id.trim() ? opts.chat_id.trim() : null;
    const laneId =
      typeof opts.lane_id === "string" && opts.lane_id.trim() ? opts.lane_id.trim() : newUuid();

    const blockedLane = () => {
      const cancelledUntil = cancelledLanes.get(laneId);
      if (cancelledUntil > Date.now()) return preErr({ state: "stopped", lane_id: laneId });
      const liveTurns = generatingTurns();
      if (activeTurns.has(laneId) && activeTurns.get(laneId).generating) {
        return preErr({
          state: "error",
          error: "generation_already_active",
          detail: "lane already has an active response",
          lane_id: laneId,
          chat_id: activeTurns.get(laneId).chatId || chatId,
        });
      }
      if (chatId) {
        const sameChat = liveTurns.find((t) => t.chatId === chatId);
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
      if (liveTurns.length >= MAX_CONCURRENT_GENERATING) {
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

    // Reuse cached accountId across turns/tool rounds (avoids redundant GET /me
    // per round); refresh on cold boot, TTL expiry, or explicit identity mismatch.
    const expectedAccountId =
      typeof opts.expected_account_id === "string" && opts.expected_account_id.trim()
        ? opts.expected_account_id.trim()
        : null;
    const accountCacheFresh =
      Boolean(cachedAccountId) && Date.now() - cachedAccountVerifiedAt < ACCOUNT_CACHE_TTL_MS;
    const mustRefreshAccount =
      !accountCacheFresh ||
      (expectedAccountId && cachedAccountId !== expectedAccountId) ||
      (!candidate && (opts.verify_identity === true || Boolean(expectedAccountId)));
    let dispatchAccountId = cachedAccountId;
    let observedIdentity = cachedAccountId;
    if (mustRefreshAccount) {
      let me = await apiFetch("/me");
      for (let attempt = 0; attempt < 4 && !me.ok && me.status === 0 && isElectronAppOrigin(); attempt++) {
        await new Promise((r) => setTimeout(r, 1500));
        me = await apiFetch("/me");
      }
      if (!me.ok || !me.json) {
        if (me.status === 401 || me.status === 403 || me.status === 432) {
          return preErr({
            state: "error",
            error: "login_required",
            detail: "ChatGPT account login required",
          });
        }
        return preErr({
          state: "error",
          error: `backend_http_${me.status}`,
          detail: me.text,
          ...(me.retry_after ? { retry_after: me.retry_after } : {}),
        });
      }
      const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
      const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
      cachedAccountId = personalOrg?.id || me.json.account_id || null;
      dispatchAccountId = cachedAccountId;
      observedIdentity = dispatchAccountId || me.json.id || null;
      if (candidate && !dispatchAccountId && me.json.id) {
        dispatchAccountId = await verifiedNativeAccountForUser(me.json.id);
        cachedAccountId = dispatchAccountId;
        observedIdentity = dispatchAccountId;
      }
      if (cachedAccountId) {
        cachedAccountVerifiedAt = Date.now();
      }
      if ((opts.verify_identity && !observedIdentity) || (candidate && !dispatchAccountId)) {
        return preErr({ state: "error", error: "pinned_account_unavailable", detail: "verified ChatGPT account ID unavailable" });
      }
      if (expectedAccountId) {
        if (observedIdentity !== expectedAccountId) {
          return preErr({ state: "error", error: "pinned_account_mismatch", detail: "active ChatGPT account does not match pinned session" });
        }
        if (!dispatchAccountId) {
          dispatchAccountId = await verifiedNativeAccountForUser(expectedAccountId);
          if (!dispatchAccountId) {
            return preErr({ state: "error", error: "pinned_account_unavailable", detail: "verified ChatGPT account ID unavailable" });
          }
          cachedAccountId = dispatchAccountId;
          cachedAccountVerifiedAt = Date.now();
        }
      }
    }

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
      const convRes = await apiFetch(`/conversation/${encodeURIComponent(chatId)}`,
        opts.strict_project && dispatchAccountId
          ? { headers: { "X-OpenAI-Expected-Account-Id": dispatchAccountId } }
          : undefined);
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
      if (!remoteNode) {
        return preErr({
          state: "error",
          error: "remote_head_unavailable",
          detail: "target conversation current_node is missing",
          chat_id: chatId,
        });
      }
      if (convRes.json.mapping?.[remoteNode]?.message?.status === "in_progress") {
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
      if ((opts.strict_project || ((expectedAccountId || candidate) && projectId)) &&
          (convRes.json.gizmo_id || null) !== projectId) {
        return preErr({ state: "error", error: "pinned_project_mismatch", detail: "target conversation belongs to a different project" });
      }
      if (!candidate) {
        parentMessageId = remoteNode;
        if (!projectId && typeof convRes.json.gizmo_id === "string" && convRes.json.gizmo_id) {
          projectId = convRes.json.gizmo_id;
        }
      } else if (remoteNode !== parentMessageId) {
        const missed = extractMissedRemoteTurns(convRes.json, parentMessageId);
        if (!missed.reached) {
          return preErr({
            state: "error",
            error: "stale_conversation_branch",
            detail: "pinned parent node is not an ancestor of current conversation head",
            current_node: remoteNode,
          });
        }
        if (missed.visible.length > 0) {
          missedRemoteSyncText = formatMissedRemoteTurnsCommentary(missed.visible);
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

    const userMsgId = newUuid();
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

    let resolveDone;
    const donePromise = new Promise((resolve) => {
      resolveDone = resolve;
    });

    let done = false;
    const turn = {
      dispatched: false,
      laneId,
      startedAt: new Date().toISOString(),
      requestId: null,
      conduitToken: null,
      chatId,
      projectId,
      model: modelSlug,
      generating: true,
      stopped: false,
      error: null,
      messageId: null,
      lastNodeId: null,
      assistantText: "",
      items: new Map(),
      donePromise,
      resolveDone: () => {
        if (done) return;
        done = true;
        turn.generating = false;
        resolveDone();
        if (turn.dispatched && opts.orch_wake === true && typeof globalThis.__termuxOrchWake === "function") {
          globalThis.__termuxOrchWake("settled");
        }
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

    const preserveText = opts.preserve_text === true;
    const utf8Bytes = (str) => new TextEncoder().encode(str).byteLength;
    const latestAnswers = new Map(); // msgKey -> { id, msgKey, text }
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
    const publicSummaryParts = new Map(); // itemId -> text (genuine reasoning summaries, excl. MCP/recap)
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
        publicSummaryParts.delete(item.id);
        emitStream({ kind: "item_remove", item_id: item.id });
      }
    };

    const upsertProgressItem = (itemId, itemKind, rawText, committed, eligible = false, isPublicSummary = false) => {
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
      if (isPublicSummary) publicSummaryParts.set(itemId, text);
      if (committed && itemKind === "reasoning_summary") noteCommittedReasoning(text);
      publishProgress(item);
    };

    const isMessageCommitted = (msg) =>
      Boolean((typeof msg.status === "string" && msg.status !== "in_progress") || msg.end_turn === true);

    const recordMessage = (msg) => {
      if (!msg || typeof msg !== "object" || turn.stopped || turn.settled) return;
      turn.hadStreamMessages = true;
      if (msg.id && msg.author?.role === "assistant") {
        turn.lastNodeId = msg.id;
      }
      const content = msg.content;
      const contentType = content?.content_type;
      const msgKey = String(msg.id || turn.messageId || `anon_${turn.items.size}`);
      const msgCommitted = isMessageCommitted(msg);

      const mcpProgress = extractMcpProgressLabel(msg);
      if (mcpProgress) {
        removeAnswer(msgKey);
        if (msg.author?.role === "assistant" || msgCommitted) {
          upsertProgressItem(`mcp:${msgKey}`, "reasoning_summary", mcpProgress, msgCommitted, true, false);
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
            upsertProgressItem(`thought:${msgKey}:${i + 1}`, "reasoning_summary", formatted, thoughtCommitted, true, true);
          }
        } else {
          const direct = formatThoughtEntry({ summary: content.summary, content: content.content, chunks: content.chunks });
          const fallback = direct || (extractRawPartsText(msg) || "").trim();
          if (fallback) {
            emittedThought = true;
            upsertProgressItem(`thought:${msgKey}`, "reasoning_summary", fallback, msgCommitted, true, true);
          }
        }
        if (!emittedThought) {
          const titles = extractVisibleReasoningTitles(msg);
          for (let i = 0; i < titles.length; i++) {
            upsertProgressItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], Boolean(i + 1 < titles.length || msgCommitted), true, true);
          }
        }
        return;
      }

      if (contentType === "reasoning_recap") {
        removeAnswer(msgKey);
        if (!canExposeReasoning(msg)) return;
        const recap = typeof content.content === "string" ? content.content : extractRawPartsText(msg);
        if (typeof recap === "string" && recap.trim()) {
          upsertProgressItem(`recap:${msgKey}`, "reasoning_summary", recap.trim(), msgCommitted, true, false);
        }
        return;
      }

      if (msg.channel === "analysis") {
        removeAnswer(msgKey);
        if (!canExposeReasoning(msg) || msg.author?.role !== "assistant") return;
        const analysisText = extractRawPartsText(msg);
        if (analysisText && analysisText.trim()) {
          upsertProgressItem(`analysis:${msgKey}`, "reasoning_summary", analysisText.trim(), msgCommitted, true, true);
        }
        return;
      }

      if (canExposeReasoning(msg)) {
        const titles = extractVisibleReasoningTitles(msg);
        for (let i = 0; i < titles.length; i++) {
          upsertProgressItem(`title:${msgKey}:${i}`, "reasoning_summary", titles[i], Boolean(i + 1 < titles.length || msgCommitted), true, true);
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
        upsertProgressItem(`commentary:${msgKey}`, "commentary", raw, msgCommitted, false, false);
        return;
      }
      // Publish revisable visible snapshots; remote settlement remains authoritative.
      latestAnswers.set(msgKey, {
        id: `answer:${msgKey}`, msgKey, text: raw,
        visibleFinal: msg.channel === "final" || msgCommitted,
      });
      if (!msgCommitted || lastLiveAnswer) publishAnswerSnapshot();
    };

    let sawDecodedEvent = false;
    const handleStreamPayload = (cid, msg, isInput) => {
      if (turn.settled || turn.stopped) return;
      if (typeof cid === "string" && cid) {
        if (candidate && turn.chatId && turn.chatId !== cid) {
          turn.error = { code: "native_chat_changed", detail: "stream changed its original conversation identity" };
          return;
        }
        if (opts.handoff === true && !turn.chatId) {
          emitStream({ kind: "chat_identified", chat_id: cid });
        }
        turn.chatId = cid;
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
        if (turn.settled || turn.stopped) return;
        sawDecodedEvent = true;
        if (!ev || typeof ev !== "object") return;
        activity();
        observeUsage(ev.payload?.usage || ev.update?.usage);
        const cid = ev?.update?.conversationId || ev?.payload?.conversation_id;
        const msg = ev?.update?.type === "message" ? ev.update.message : ev?.payload?.message;
        handleStreamPayload(cid, msg, ev?.isInputMessage === true);
      },
      onUpdate: (update) => {
        if (turn.settled || turn.stopped || sawDecodedEvent || !update || typeof update !== "object") return;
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
      if (turn.settled || turn.stopped) return;
      turn.settled = true;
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
      } else if (publicSummaryParts.size > 0) {
        const pubSummary = Array.from(publicSummaryParts.values()).join("\n\n").trim();
        if (pubSummary) {
          finalAnswerItems = [{ id: "answer:public_summary", kind: "answer", text: pubSummary, committed: true }];
        }
      }

      if (finalAnswerItems.length === 0 && !turn.error) {
        turn.outputUnavailable = true;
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
      turn.assistantText = finalAnswerItems.map((a) => a.text).join("\n\n");
      emitStream({
        kind: "turn_completed",
        chat_id: turn.chatId,
        message_id: turn.messageId,
      });
    };

    try {
      if (turn.stopped) {
        turn.generating = false;
        turn.resolveDone();
        return preErr({ state: "stopped", lane_id: laneId });
      }
      if (Date.now() < retryAfterUntil) {
        turn.generating = false;
        turn.resolveDone();
        return preErr({
          state: "error",
          error: "backend_http_429",
          detail: "Retry-After cooldown",
          retry_after: String(Math.ceil((retryAfterUntil - Date.now()) / 1000)),
        });
      }
      if (missedRemoteSyncText && syncedRemoteNode) {
        upsertProgressItem(`sync:${chatId}:${syncedRemoteNode}`, "commentary", missedRemoteSyncText, true, false, false);
      }
      const limited = await sendBudget.acquire(() => turn.stopped);
      if (turn.stopped || (limited && limited.cancelled)) {
        turn.generating = false;
        turn.resolveDone();
        return preErr({ state: "stopped", lane_id: laneId });
      }
      if (limited) {
        turn.error = { code: limited.error, detail: limited.text, retry_after: limited.retry_after };
        turn.generating = false;
        turn.resolveDone();
        return preErr(backendFailure(limited));
      }
      if (Date.now() < retryAfterUntil) {
        const ra = String(remainingRetryAfterSecs());
        turn.error = { code: "backend_http_429", detail: "Retry-After cooldown", retry_after: ra };
        turn.generating = false;
        turn.resolveDone();
        return preErr({ state: "error", error: "backend_http_429", detail: "Retry-After cooldown", retry_after: ra });
      }
      if (turn.stopped) {
        turn.generating = false;
        turn.resolveDone();
        return preErr({ state: "stopped", lane_id: laneId });
      }
      turn.dispatched = true;
      const handle = await client.startCompletionStream({
        request: requestPayload,
        expectedAccountId: dispatchAccountId || undefined,
        turnTraceId: newUuid(),
        ...observeCompletion,
        onComplete: (result) => {
          if (turn.settled || turn.stopped) return;
          turn.completedRemote = true;
          observeUsage(result?.usage);
          settleItems();
          turn.resolveDone();
        },
        onError: (err) => {
          if (turn.settled || turn.stopped) return;
          turn.settled = true;
          const code = err?.errorCode || (err?.responseStatus ? `backend_http_${err.responseStatus}` : "completion_stream_error");
          const detail = err?.error || err?.message || String(err || "completion stream failed");
          const is429 = err?.responseStatus === 429 || String(code) === "backend_http_429";
          const retry_after = noteRetryAfter(err, is429);
          turn.error = {
            code: String(code),
            detail: truncate(String(detail), 512),
            ...(retry_after ? { retry_after } : {}),
          };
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
          new Promise((resolve) => {
            timer = setTimeout(resolve, waitMs);
          }),
        ]);
      } finally {
        clearTimeout(timer);
      }
    }

    if (turn.error) {
      const remoteHead = turn.lastNodeId || turn.messageId || null;
      return {
        state: "error",
        lane_id: turn.laneId,
        error: turn.error.code,
        detail: turn.error.detail,
        chat_id: turn.chatId,
        ...(turn.completedRemote ? { remote_settled: true } : {}),
        ...(turn.completedRemote && remoteHead ? { remote_head: remoteHead } : {}),
        ...(turn.error.retry_after ? { retry_after: turn.error.retry_after } : {}),
        ...(observedIdentity ? { account_id: observedIdentity } : {}),
      };
    }

    if (turn.generating) {
      return {
        state: "in_progress",
        lane_id: turn.laneId,
        chat_id: turn.chatId,
        message_id: turn.messageId,
        assistant_text: "",
        tool_calls: [],
        generating: true,
      };
    }

    const hasAnswerItem = [...turn.items.values()].some((item) => item.kind === "answer" && item.text);
    if (!candidate && !hasAnswerItem && !turn.hadStreamMessages && turn.chatId) {
      const rd = await readChat({ chat_id: turn.chatId, limit: 10 });
      if (rd.state === "ok" && Array.isArray(rd.messages)) {
        const userIdx = rd.messages.findIndex((m) => m.id === userMsgId);
        if (userIdx >= 0) {
          const lastA = [...rd.messages.slice(userIdx + 1)].reverse().find((m) => m.role === "assistant");
          if (lastA && lastA.text) {
            const fid = `answer:${lastA.id || "fallback"}`;
            turn.items.set(fid, { id: fid, kind: "answer", text: lastA.text, committed: true });
            turn.messageId = lastA.id;
            turn.assistantText = lastA.text;
            turn.outputUnavailable = false;
          }
        }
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
    const finalAssistantText = answerParts.join("\n\n");
    turn.assistantText = finalAssistantText;
    return {
      state: turn.stopped ? "stopped" : "settled",
      lane_id: turn.laneId,
      chat_id: turn.chatId,
      message_id: turn.messageId,
      ...(observedIdentity ? { account_id: observedIdentity } : {}),
      ...(candidate && remoteHead ? { remote_head: remoteHead } : {}),
      ...(turn.usage ? { usage: turn.usage } : {}),
      ...(turn.outputUnavailable ? { output_unavailable: true } : {}),
      items: normalizedItems,
      reasoning_summary: finalReasoningSummary,
      assistant_text: finalAssistantText,
      tool_calls: [],
      generating: false,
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
        const orgs = me.json.orgs && Array.isArray(me.json.orgs.data) ? me.json.orgs.data : [];
        const personalOrg = orgs.find((o) => o.is_personal) || orgs[0] || null;
        cachedAccountId = personalOrg?.id || me.json.account_id || cachedAccountId;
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

import assert from "node:assert/strict";
import { createHash, webcrypto } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const DRIVER_SRC = fs.readFileSync(
  path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src/page_driver.js"),
  "utf8"
);

function createMockEnv({ url = "https://chatgpt.com/c/conv-12345678", apiMap = {}, completionBehavior, stopBehavior, localFunctionSubmit, now = Date.now, afterBackendCall = () => {}, admissionBehavior, startupBehavior, ignoreAdmission = false } = {}) {
  const startCalls = [];
  const cancelCalls = [];
  const stopCalls = [];
  const streamUpdates = [];
  const identityUpdates = [];

  const mockCompletionClient = {
    scope: { get: () => mockCompletionClient },
    async startCompletionStream(args) {
      if (startupBehavior) await startupBehavior(args);
      if (!ignoreAdmission) await args.beforeFirstDispatch();
      args.startupSignal.throwIfAborted();
      startCalls.push(args);
      if (completionBehavior) {
        return completionBehavior(args);
      }
      queueMicrotask(() => {
        args.onUpdate?.({
          type: "message",
          conversationId: args.request.conversation_id || "conv-new-1",
          message: {
            id: "msg-thought",
            author: { role: "assistant" },
            status: "finished_successfully",
            content: { content_type: "thoughts", parts: ["PRIVATE_THOUGHT_MUST_NOT_LEAK"] },
          },
        });
        args.onUpdate?.({
          type: "message",
          conversationId: args.request.conversation_id || "conv-new-1",
          message: {
            id: "msg-final",
            author: { role: "assistant" },
            recipient: "all",
            channel: "final",
            status: "finished_successfully",
            content: {
              content_type: "text",
              parts: ["Sure!"],
            },
          },
        });
        args.onUpdate?.({
          type: "message",
          conversationId: args.request.conversation_id || "conv-new-1",
          message: {
            id: "42",
            author: { role: "assistant" },
            recipient: "local.exec_command",
            status: "finished_successfully",
            content: {
              content_type: "code",
              text: '{"cmd":"ls"}',
            },
          },
        });
        args.onComplete?.({ reason: "done" });
      });
      return { streamRequestId: "stream-1", prepareResponse: { conduit_token: "ctok-1" } };
    },
    cancelStream(reqId) {
      cancelCalls.push(reqId);
    },
    async stopCompletion(body, meta) {
      stopCalls.push({ body, meta });
      if (stopBehavior) return stopBehavior(body, meta);
    },
  };

  let uuidSeq = 0;
  const sandbox = {
    location: new URL(url),
    window: { location: new URL(url) },
    document: {
      querySelector: () => null,
      querySelectorAll: () => [],
      getElementById: () => null,
    },
    crypto: { randomUUID: () => `uuid-test-${++uuidSeq}`, subtle: webcrypto.subtle },
    __termuxMockCompletionClient: mockCompletionClient,
    __termuxMockLocalFunctionSubmit: localFunctionSubmit,
    __termuxChatGptStream: (data) => {
      const event = JSON.parse(data);
      if (["reserved", "admission", "conversation_identity"].includes(event.kind)) {
        identityUpdates.push(event);
        if (event.kind === "admission") {
          const ack = () => sandbox.__termuxChatGptDriver.acknowledgeAdmission(event.lane_id, event.token);
          if (admissionBehavior) admissionBehavior(event, ack, sandbox.__termuxChatGptDriver);
          else ack();
        }
      } else {
        streamUpdates.push(event);
      }
    },
    fetch: async (reqUrl, opts = {}) => {
      afterBackendCall();
      const key = `${(opts.method || "GET").toUpperCase()} ${reqUrl}`;
      const hit = apiMap[key] || apiMap[reqUrl];
      if (!hit) {
        return { ok: false, status: 404, text: async () => JSON.stringify({ error: "not_found" }) };
      }
      const body = typeof hit.body === "function" ? hit.body(opts) : hit.body;
      return {
        ok: hit.status >= 200 && hit.status < 300,
        status: hit.status,
        text: async () => (typeof body === "string" ? body : JSON.stringify(body)),
      };
    },
    setTimeout: (fn, ms) => setTimeout(fn, Math.min(ms || 0, 50)),
    clearTimeout,
    AbortController,
    Intl,
    URL,
    Date: class extends Date { static now() { return now(); } },
    TextEncoder,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(DRIVER_SRC, sandbox);
  const driver = sandbox.__termuxChatGptDriver;
  const send = driver.sendMessage;
  let gate = 0;
  driver.sendMessage = (opts = {}) => send({ ...opts, admission_token: `fixture-gate-${++gate}` });
  return { driver, startCalls, cancelCalls, stopCalls, streamUpdates, identityUpdates };
}

test("account-only status uses the same verified pin as native dispatch when /me omits it", async () => {
  const reads=[];
  const { driver }=createMockEnv({apiMap:{
    "GET /backend-api/me":{status:200,body:options=>{
      const scope=options.headers?.["X-OpenAI-Expected-Account-Id"];
      reads.push(scope || "unscoped");
      return {id:scope === "other-account" ? "other-user" : "fixture-user"};
    }},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{
      accounts:{"other-account":{account:{}}, "verified-account":{account:{}}}
    }}
  }});
  const status=await driver.status({account_only:true});
  assert.equal(status.auth_state,"authenticated");
  assert.equal(status.account.id,"fixture-user");
  assert.equal(status.account.account_id,"verified-account");
  assert.deepEqual(reads,["unscoped","other-account","verified-account"]);
  const result=await driver.sendMessage({lane_id:"pinned",expected_account_id:"verified-account",prompt:"fixture",wait_ms:1000});
  assert.equal(result.state,"settled");
  assert.equal(result.account_id,status.account.account_id);
});

test("page_driver status, chats, linear branch read (no private thoughts), projects, project send, and tool callback parsing", async () => {
  let time = Date.now();
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: { id: "u1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
      },
      "GET /backend-api/models": {
        status: 200,
        body: { models: [{ slug: "gpt-5-6", title: "GPT-5.6", max_tokens: 128000 }] },
      },
      "GET /backend-api/conversations?offset=0&limit=20&order=updated&is_archived=false": {
        status: 200,
        body: { total: 2, items: [{ id: "conv-12345678", title: "Demo Chat", create_time: 100, update_time: 200 }] },
      },
      "GET /backend-api/conversation/conv-12345678": {
        status: 200,
        body: {
          title: "Demo Chat",
          gizmo_id: "g-p-1",
          current_node: "n3",
          mapping: {
            n1: { parent: null, message: { id: "m1", author: { role: "user" }, content: { content_type: "text", parts: ["Hi"] } } },
            n2: { parent: "n1", message: { id: "m2", author: { role: "assistant" }, content: { content_type: "thoughts", parts: ["PRIVATE_THOUGHT_MUST_NOT_LEAK"] } } },
            n3: {
              parent: "n2",
              message: {
                id: "m3",
                author: { role: "assistant" },
                content: { content_type: "text", parts: ["Earlier reply"] },
              },
            },
          },
        },
      },
      "PATCH /backend-api/conversation/conv-12345678": { status: 200, body: { success: true } },
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0": {
        status: 200,
        body: { items: [{ gizmo: { gizmo: { id: "g-p-1", display: { name: "Proj 1" } } } }] },
      },
      "POST /backend-api/projects": {
        status: 200,
        body: { resource: { gizmo: { id: "g-p-created", display: { name: "New Proj" } } } },
      },
    },
  });

  const st = await driver.status();
  assert.equal(st.auth_state, "authenticated");
  assert.equal(st.completion_ready, true);
  assert.equal(st.ui_state, "ready");
  assert.equal(st.models[0].slug, "gpt-5-6");
  assert.equal(st.models[0].title, "GPT-5.6");
  assert.equal(st.models[0].description, null);
  assert.equal(st.models[0].max_tokens, 128000);
  assert.deepEqual(Array.from(st.models[0].tags), []);

  const list = await driver.listChats({ limit: 20 });
  assert.equal(list.chats.length, 1);
  assert.equal(list.next_cursor, "1");

  const rd = await driver.readChat({ chat_id: "conv-12345678" });
  assert.equal(rd.messages.length, 2);
  assert.ok(!JSON.stringify(rd).includes("PRIVATE_THOUGHT_MUST_NOT_LEAK"));

  const ren = await driver.renameChat({ chat_id: "conv-12345678", title: "New Title" });
  assert.equal(ren.state, "ok");

  const projs = await driver.listProjects({});
  assert.equal(projs.projects[0].id, "g-p-1");

  const createdProj = await driver.createProject({ name: "New Proj", instructions: "Goal" });
  assert.equal(createdProj.state, "ok");
  assert.equal(createdProj.project_id, "g-p-created");
  assert.equal(createdProj.name, "New Proj");

  // Multi-turn continuation on existing chat_id inherits current_node + gizmo_id + model + mapped reasoning_effort
  // and omits retired local_function_names/local_function_signatures.
  const sent = await driver.sendMessage({
    chat_id: "conv-12345678",
    prompt: "List directory",
    model: "gpt-5-6-thinking",
    reasoning_effort: "low",
    wait_ms: 1000,
  });
  assert.equal(sent.state, "settled");
  assert.equal(sent.chat_id, "conv-12345678");
  assert.equal(sent.assistant_text, "Sure!");
  assert.equal(sent.tool_calls, undefined);

  const wire = startCalls[0].request;
  assert.equal(wire.conversation_id, "conv-12345678");
  assert.equal(wire.parent_message_id, "n3");
  assert.equal(wire.gizmo_id, "g-p-1");
  assert.equal(wire.conversation_mode.kind, "gizmo_interaction");
  assert.equal(wire.model, "gpt-5-6-thinking");
  assert.equal(wire.thinking_effort, "min");
  assert.equal(wire.local_function_names, undefined);
  assert.equal(wire.local_function_signatures, undefined);
  assert.equal(wire.messages[0].content.parts[0], "List directory");

  time += 5000;
  // Instant model rejects explicit thinking effort instead of silently dropping it.
  const badInstant = await driver.sendMessage({
    prompt: "Quick reply",
    model: "gpt-5-6-instant",
    reasoning_effort: "medium",
    is_continuation: true,
    wait_ms: 1000,
  });
  assert.equal(badInstant.state, "rejected");
  assert.equal(badInstant.executed, false);
  assert.equal(badInstant.error, "invalid_reasoning_effort");
  assert.equal(startCalls.length, 1);

  // Instant model with explicit "none" effort succeeds and omits thinking_effort (ChatGPT 422 avoidance).
  await driver.sendMessage({
    prompt: "Quick reply",
    model: "gpt-5-6-instant",
    reasoning_effort: "none",
    is_continuation: true,
    wait_ms: 1000,
  });
  assert.equal(startCalls[1].request.thinking_effort, undefined);
  assert.equal(startCalls[1].request.local_function_names, undefined);
  assert.equal(startCalls[1].request.local_function_signatures, undefined);
});

test("page_driver multi-lane parallel execution, per-chat collision guard, isolated observeChat, and targeted stopGeneration", async () => {
  let seq = 0;
  const { driver, cancelCalls, stopCalls } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: { id: "u1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
      },
      "GET /backend-api/models": {
        status: 200,
        body: { models: [{ slug: "gpt-6-sol-wm", title: "GPT-6 Sol" }] },
      },
    },
    completionBehavior(args) {
      const idx = ++seq;
      const cid = `conv-live-${idx + 8}`;
      const text = `Streaming chunk lane ${idx}...`;
      queueMicrotask(() => {
        args.onUpdate?.({
          type: "message",
          conversationId: cid,
          message: {
            id: `msg-partial-${idx}`,
            author: { role: "assistant" },
            content: { content_type: "text", parts: [text] },
          },
        });
      });
      return { streamRequestId: `stream-live-${idx}`, prepareResponse: { conduit_token: `ctok-${idx}` } };
    },
  });

  // Lane 1 starts with short wait_ms -> returns in_progress
  const first = await driver.sendMessage({ prompt: "Long essay A", project_id: "g-p-9", wait_ms: 30 });
  assert.equal(first.state, "in_progress");
  assert.equal(first.generating, true);
  assert.equal(first.chat_id, "conv-live-9");
  assert.equal(first.assistant_text, "");
  assert.ok(first.lane_id);

  // Concurrent send to the SAME chat_id MUST fail closed with generation_already_active
  const sameChatBusy = await driver.sendMessage({
    chat_id: "conv-live-9",
    prompt: "Duplicate write to same chat",
    wait_ms: 30,
  });
  assert.equal(sameChatBusy.state, "rejected");
  assert.equal(sameChatBusy.error, "generation_already_active");

  // Concurrent send to a NEW independent chat MUST run in parallel as Lane 2!
  const second = await driver.sendMessage({ prompt: "Long essay B", project_id: "g-p-9", wait_ms: 30 });
  assert.equal(second.state, "in_progress");
  assert.equal(second.generating, true);
  assert.equal(second.chat_id, "conv-live-10");
  assert.equal(second.assistant_text, "");
  assert.notEqual(second.lane_id, first.lane_id);

  // status() reports both active parallel lanes
  const st = await driver.status();
  assert.equal(st.generating, true);
  assert.equal(st.active_turn_count, 2);
  assert.equal(st.active_turns.length, 2);

  const obs1 = await driver.observeChat({ lane_id: first.lane_id, chat_id: first.chat_id });
  const obs2 = await driver.observeChat({ lane_id: second.lane_id, chat_id: second.chat_id });
  assert.equal(obs1.state, "in_progress");
  assert.equal(obs2.state, "in_progress");
  assert.equal((await driver.stopGeneration({})).state, "rejected");
  assert.equal((await driver.stopGeneration({ lane_id: first.lane_id, chat_id: second.chat_id })).state, "not_found");
  assert.equal(stopCalls.length, 0);

  const stop1 = await driver.stopGeneration({ chat_id: first.chat_id });
  assert.equal(stop1.state, "in_progress");
  assert.equal(stop1.remaining_active_count, 2);
  assert.equal(stopCalls.length, 1);
  assert.equal(stopCalls[0].body.conversation_id, first.chat_id);
  assert.deepEqual(cancelCalls, []);
  assert.equal((await driver.observeChat({ lane_id: second.lane_id })).state, "in_progress");
  const stop2 = await driver.stopGeneration({ lane_id: second.lane_id });
  assert.equal(stop2.state, "in_progress");
  assert.equal(stopCalls[1].body.conversation_id, second.chat_id);
  assert.deepEqual(cancelCalls, []);

});

test("page_driver on app://- Electron origin uses appServices.httpFetch with per-request isolation", async () => {
  const seenRequests = [];
  const cancelledIds = [];
  let failCleanup = false;
  let slowBodyFor = null;
  let seq = 0;

  const routes = {
    "GET /me": {
      status: 200,
      body: { id: "u-electron", name: "Desktop User", orgs: { data: [{ id: "acc-e1", title: "Plus", is_personal: true }] } },
    },
    "GET /models": {
      status: 200,
      body: {
        models: [
          {
            slug: "gpt-5-6",
            title: "GPT-5.6",
            description: "Flagship AppHost model",
            max_tokens: 128000,
            tags: ["default"],
          },
        ],
      },
    },
    "GET /conversations?offset=0&limit=5&order=updated&is_archived=false": {
      status: 200,
      body: { total: 1, items: [{ id: "c-el-1", title: "App Chat", create_time: 10, update_time: 20 }] },
    },
    "GET /conversation/fast-ok": {
      status: 200,
      body: { title: "Fast", current_node: "n1", mapping: {} },
    },
    "GET /conversation/slow-hang": {
      status: 200,
      body: { title: "Slow", current_node: "n2", mapping: {} },
    },
  };

  function makeReadableBody(bytes, hang) {
    let done = false;
    return {
      getReader() {
        return {
          async read() {
            if (hang) {
              return new Promise(() => {});
            }
            if (done) return { done: true, value: undefined };
            done = true;
            return { done: false, value: bytes };
          },
          cancel() {
            if (failCleanup) throw new Error("reader_cancel_boom");
            return Promise.resolve();
          },
          releaseLock() {
            if (failCleanup) throw new Error("release_lock_boom");
          },
        };
      },
    };
  }

  const httpFetch = {
    fetch(reqId, init) {
      seenRequests.push({ reqId, ...init });
      const key = `${init.method} ${init.url}`;
      const hit = routes[key];
      const status = hit ? hit.status : 404;
      const raw = hit ? (typeof hit.body === "string" ? hit.body : JSON.stringify(hit.body)) : JSON.stringify({ error: "not_found" });
      const bytes = new TextEncoder().encode(raw);
      const headers = new Headers(hit?.headers || []);
      const hang = slowBodyFor && init.url === slowBodyFor;
      const resObj = {
        response: {
          status,
          headers,
          body: makeReadableBody(bytes, hang),
        },
        [Symbol.dispose]() {
          if (failCleanup) throw new Error("result_dispose_boom");
        },
      };
      const p = Promise.resolve(resObj);
      p[Symbol.dispose] = () => {
        if (failCleanup) throw new Error("request_dispose_boom");
      };
      return p;
    },
    cancel(reqId) {
      cancelledIds.push(reqId);
      if (failCleanup) return Promise.reject(new Error("cancel_reject_boom"));
      return Promise.resolve();
    },
  };

  const ownerModule = {
    appHost: {},
    appServices: { httpFetch },
    setAppHost() {},
    setAppServices() {},
  };
  const ownerFactory = function () {
    return { appHost: 1, appServices: 1, setAppHost: 1, setAppServices: 1 };
  };
  const wpReq = (id) => (id === "owner" ? ownerModule : {});
  wpReq.m = { owner: ownerFactory };

  const sandbox = {
    location: new URL("app://-/index.html"),
    __termuxWebpackRequire: wpReq,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    ArrayBuffer,
    Headers,
    crypto: { randomUUID: () => `uuid-${++seq}` },
    window: {
      location: new URL("app://-/index.html"),
      webpackChunk_N_E: {
        push(entry) {
          entry[2](wpReq);
        },
      },
    },
    document: {
      querySelector: () => null,
      querySelectorAll: () => [],
      getElementById: () => null,
    },
    fetch: async () => {
      throw new Error("raw fetch must not be called on app://- origin");
    },
    setTimeout: (fn, ms) => setTimeout(fn, Math.min(ms || 0, 50)),
    clearTimeout,
    Intl,
    URL,
    Date,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(DRIVER_SRC, sandbox);

  const driver = sandbox.__termuxChatGptDriver;
  const st = await driver.status();
  assert.equal(st.transport, "app_host_http_fetch");
  assert.equal(st.auth_state, "authenticated");
  assert.equal(st.account.id, "u-electron");
  assert.equal(st.models[0].slug, "gpt-5-6");
  assert.equal(st.models[0].title, "GPT-5.6");
  assert.equal(st.models[0].description, "Flagship AppHost model");
  assert.equal(st.models[0].max_tokens, 128000);
  assert.deepEqual(Array.from(st.models[0].tags), ["default"]);
  assert.equal(seenRequests[0].headers["X-OpenAI-Attach-Auth"], "1");

  // Cleanup exceptions must not replace observed 200 response
  failCleanup = true;
  const chats = await driver.listChats({ limit: 5 });
  assert.equal(chats.state, "ok");
  assert.equal(chats.chats[0].id, "c-el-1");
  failCleanup = false;

  // Delayed body timeout must NOT fail another concurrent GET
  slowBodyFor = "/conversation/slow-hang";
  const [slowRes, fastRes] = await Promise.all([
    driver.readChat({ chat_id: "slow-hang", timeout_ms: 40 }),
    driver.readChat({ chat_id: "fast-ok" }),
  ]);
  slowBodyFor = null;
  assert.equal(fastRes.state, "ok");
  assert.equal(slowRes.state, "error");
  assert.ok(cancelledIds.length > 0);

  routes["GET /me"] = { status: 401, body: { error: "unauthorized" } };
  const unauth = await driver.status();
  assert.equal(unauth.auth_state, "login_required");

  routes["GET /me"] = { status: 429, body: { error: "rate_limited" }, headers: [["Retry-After", "37"]] };
  const limited = await driver.status();
  assert.equal(limited.retry_after, "37");

  routes["GET /me"] = { status: 200, body: "x".repeat(8 * 1024 * 1024 + 1) };
  const oversized = await driver.status();
  assert.match(oversized.backend_error || "", /response_too_large/);
});

test("page_driver does not leak stale text, surfaces MCP progress, observeChat reports async error, and listProjects cursor works", async () => {
  let streamErrCb = null;
  const { driver, startCalls } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: { id: "u1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
      },
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&cursor=page2": {
        status: 200,
        body: { items: [{ gizmo: { gizmo: { id: "g-p-2", display: { name: "Proj 2" } } } }], cursor: null },
      },
      "GET /backend-api/conversation/conv-tool-only": {
        status: 200,
        body: {
          title: "MCP Turn",
          current_node: "n2",
          mapping: {
            n1: { parent: null, message: { id: "m1", author: { role: "user" }, content: { content_type: "text", parts: ["Turn 1"] } } },
            n2: { parent: "n1", message: { id: "m2", author: { role: "assistant" }, content: { content_type: "text", parts: ["STALE_TURN_1_TEXT"] } } },
          },
        },
      },
    },
    completionBehavior(args) {
      if (args.request.conversation_id === "conv-tool-only") {
        queueMicrotask(() => {
          args.onUpdate?.({
            type: "message",
            conversationId: "conv-tool-only",
            message: {
              id: "msg-mcp-call",
              author: { role: "assistant" },
              recipient: "TermuxShell.termux_shell",
              status: "finished_successfully",
              content: { content_type: "code", text: "{\"command\":\"SECRET_ARG\"}" },
            },
          });
          args.onUpdate?.({
            type: "message",
            conversationId: "conv-tool-only",
            message: {
              id: "msg-mcp-done",
              author: { role: "tool", name: "TermuxShell.termux_shell" },
              status: "finished_successfully",
              content: { content_type: "text", parts: ["SECRET_STDOUT"] },
              metadata: { tool_response_metadata: { mcp_tool_result: { isError: false } } },
            },
          });
          args.onComplete?.({ reason: "done" });
        });
      } else {
        streamErrCb = args.onError;
      }
      return { streamRequestId: "stream-x", prepareResponse: { conduit_token: "ctok-x" } };
    },
  });

  // 1. listProjects passes cursor query parameter
  const page2 = await driver.listProjects({ cursor: "page2" });
  assert.equal(page2.state, "ok");
  assert.equal(page2.projects[0].id, "g-p-2");

  // 2. MCP progress emits secret-free reasoning summaries without leaking stale turn-1 text
  const res = await driver.sendMessage({
    chat_id: "conv-tool-only",
    prompt: "Check status",
    wait_ms: 1000,
  });
  assert.equal(res.state, "settled");
  assert.equal(res.assistant_text, "");
  assert.ok(!res.assistant_text.includes("STALE_TURN_1_TEXT"));
  assert.ok(res.reasoning_summary.includes("Running TermuxShell.termux_shell"));
  assert.ok(res.reasoning_summary.includes("Completed TermuxShell.termux_shell"));
  assert.ok(!res.reasoning_summary.includes("SECRET_ARG"));
  assert.ok(!res.reasoning_summary.includes("SECRET_STDOUT"));
  assert.equal(startCalls[0].request.local_function_names, undefined);

  // 3. Async onError after in_progress MUST be surfaced by observeChat (not swallowed as settled!)
  const pending = await driver.sendMessage({ prompt: "Will fail async", wait_ms: 20 });
  assert.equal(pending.state, "in_progress");
  streamErrCb({ responseStatus: 429, message: "rate limited" });
  const obsErr = await driver.observeChat({ lane_id: pending.lane_id });
  assert.equal(obsErr.state, "unknown");
  assert.equal(obsErr.error, "backend_http_429");
});

test("page_driver listConnectors, registerConnector (create+noauth+refresh+probe), idempotency, name conflict, and refreshConnector", async () => {
  const tunnelId = "tunnel_6b03b77cf8bc8191b405430734cc50f7";
  const otherTunnelId = "tunnel_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
  const shellSchema = {
    type: "object",
    properties: { command: { type: "string" } },
    required: ["command"],
  };
  let created = false;
  let linked = false;
  let refreshed = false;
  const seenHeaders = [];

  // Simulate a paced management session while keeping all requests behind admission.
  let time = Date.now();
  const { driver } = createMockEnv({
    now: () => time,
    afterBackendCall: () => { time += 5000; },
    apiMap: {
      "GET /backend-api/accounts/check/v4-2023-04-27": {
        status: 200,
        body: {
          account_ordering: ["ws-3ebe5ee5"],
          accounts: {
            "ws-3ebe5ee5": {
              account: {
                account_id: "ws-3ebe5ee5",
                name: "Workspace",
                structure: "workspace",
                plan_type: "team",
              },
            },
          },
        },
      },
      "GET /backend-api/aip/connectors/mcp/tunnels": {
        status: 200,
        body: (opts) => {
          seenHeaders.push(opts.headers);
          return { tunnels: [{ id: tunnelId, name: "TermuxShell" }] };
        },
      },
      "POST /backend-api/aip/connectors/links/list_accessible": {
        status: 200,
        body: () => ({
          links: created
            ? [
                {
                  id: "link_1",
                  connector_id: "connector_shell_1",
                  name: "TermuxShell",
                  auth_status: "OK",
                  auth_type: "NONE",
                },
              ]
            : [],
        }),
      },
      "POST /backend-api/aip/connectors/mcp": {
        status: 200,
        body: (opts) => {
          const body = JSON.parse(opts.body);
          assert.equal(body.tunnel_id, tunnelId);
          assert.equal(body.auth_request.supported_auth[0].type, "NONE");
          created = true;
          return { connector: { id: "connector_shell_1", name: body.name, tunnel_id: body.tunnel_id } };
        },
      },
      "GET /backend-api/aip/connectors/connector_shell_1/link": {
        status: 200,
        body: () => ({
          link: linked ? { id: "link_1", connector_id: "connector_shell_1", auth_status: "OK" } : null,
        }),
      },
      "POST /backend-api/aip/connectors/links/noauth": {
        status: 200,
        body: (opts) => {
          const body = JSON.parse(opts.body);
          assert.equal(body.connector_id, "connector_shell_1");
          linked = true;
          return { id: "link_1" };
        },
      },
      "POST /backend-api/aip/connectors/mcp/refresh_actions": {
        status: 200,
        body: (opts) => {
          const body = JSON.parse(opts.body);
          assert.equal(body.link_id, "link_1");
          refreshed = true;
          return { ok: true };
        },
      },
      "POST /backend-api/ecosystem/call_mcp": {
        status: 200,
        body: {
          tools: [{ name: "termux_shell", inputSchema: shellSchema }],
        },
      },
      "GET /backend-api/aip/connectors/connector_shell_1?include_actions=true": {
        status: 200,
        body: () => ({
          id: "connector_shell_1",
          name: "TermuxShell",
          tunnel_id: tunnelId,
          actions: refreshed ? [{ name: "termux_shell", params: shellSchema }] : [],
        }),
      },
    },
  });

  const listed = await driver.listConnectors({});
  assert.equal(listed.state, "ok");
  assert.equal(listed.account_id, "ws-3ebe5ee5");
  assert.equal(listed.tunnels.length, 1);
  assert.equal(seenHeaders[0]["ChatGPT-Account-Id"], "ws-3ebe5ee5");
  assert.equal(seenHeaders[0]["OAI-Product-Sku"], "CONNECTOR_SETTING");

  const reg = await driver.registerConnector({
    name: "TermuxShell",
    description: "Termux shell MCP",
    tunnel_id: tunnelId,
  });
  assert.equal(reg.state, "ok");
  assert.equal(reg.created, true);
  assert.equal(reg.linked, true);
  assert.equal(reg.connector_id, "connector_shell_1");
  assert.equal(reg.link_id, "link_1");
  assert.equal(reg.schema_agreement, true);
  assert.equal(reg.actions[0].name, "termux_shell");

  // Re-registering the same tunnel_id is idempotent (no duplicate creation)
  const again = await driver.registerConnector({
    name: "TermuxShell",
    tunnel_id: tunnelId,
  });
  assert.equal(again.state, "ok");
  assert.equal(again.created, false);
  assert.equal(again.already_existed, true);

  // Same name with a DIFFERENT tunnel_id must fail closed with name_conflict
  const conflict = await driver.registerConnector({
    name: "TermuxShell",
    tunnel_id: otherTunnelId,
  });
  assert.equal(conflict.state, "error");
  assert.equal(conflict.error, "name_conflict");

  // Explicit refreshConnector succeeds with schema_agreement
  const ref = await driver.refreshConnector({ connector_id: "connector_shell_1" });
  assert.equal(ref.state, "ok");
  assert.equal(ref.schema_agreement, true);
});

test("page_driver observeChat inspects server stream_status for remote mobile/web turns", async () => {
  let remoteStatus = "IS_STREAMING";
  const { driver } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } },
      "GET /backend-api/conversation/conv-mobile-1/stream_status": {
        status: 200,
        body: () => ({ status: remoteStatus }),
      },
      "GET /backend-api/conversation/conv-mobile-1": {
        status: 200,
        body: {
          title: "[F1] Mobile Work",
          current_node: "n2",
          mapping: {
            n1: { parent: null, message: { id: "m1", author: { role: "user" }, content: { content_type: "text", parts: ["Status?"] } } },
            n2: { parent: "n1", message: { id: "m2", author: { role: "assistant" }, content: { content_type: "text", parts: ["Done!"] } } },
          },
        },
      },
    },
  });

  // While remote mobile turn is streaming, observeChat MUST report in_progress (no collision!)
  const busy = await driver.observeChat({ chat_id: "conv-mobile-1" });
  assert.equal(busy.state, "busy");
  assert.equal(busy.generating, true);
  assert.equal(busy.remote_stream_status, "IS_STREAMING");

  // Inactive stream and valid graph imply chat readiness, not a turn result.
  remoteStatus = "COMPLETE";
  const settled = await driver.observeChat({ chat_id: "conv-mobile-1" });
  assert.equal(settled.state, "ready");
  assert.equal(settled.generating, false);
  assert.equal(settled.remote_stream_status, "COMPLETE");
  assert.equal(settled.assistant_text, undefined);
});

test("pinned send verifies the live account and the continued chat's project before dispatch", async () => {
  let account = "acct-original";
  const { driver, startCalls } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: () => ({ account_id: account }) },
      "GET /backend-api/conversation/conv-other-project": {
        status: 200, body: { gizmo_id: "g-p-other", current_node: "node" },
      },
    },
  });
  const params = {
    expected_account_id: "acct-original",
    project_id: "g-p-pinned",
    prompt: "Resume", wait_ms: 50,
  };
  assert.equal((await driver.sendMessage(params)).state, "settled");
  assert.equal(startCalls[0].expectedAccountId, "acct-original");
  assert.equal(startCalls[0].request.gizmo_id, "g-p-pinned");
  assert.equal((await driver.sendMessage({ ...params, chat_id: "conv-other-project" })).error, "pinned_project_mismatch");
  account = "acct-replaced";
  assert.equal((await driver.sendMessage(params)).error, "pinned_account_mismatch");
  assert.equal(startCalls.length, 1);
});

test("legacy user pin verifies the native AppHost account instead of using membership order", async () => {
  let ambiguous = false;
  const accounts = {
    "personal": { account: { account_id: "personal", structure: "personal" } },
    "workspace": { account: { account_id: "workspace", structure: "workspace" } },
  };
  const { driver, startCalls } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: (opts) => {
          const expected = opts.headers?.["X-OpenAI-Expected-Account-Id"];
          if (!ambiguous && expected === "personal") return { error: "account_changed" };
          return { id: "user-pinned" };
        },
      },
      "GET /backend-api/accounts/check/v4-2023-04-27": {
        status: 200, body: { accounts },
      },
    },
  });
  const params = {
    expected_account_id: "user-pinned", project_id: "g-p-pinned",
    prompt: "Resume", wait_ms: 50,
  };
  assert.equal((await driver.sendMessage(params)).state, "settled");
  assert.equal(startCalls[0].expectedAccountId, "workspace");
  ambiguous = true;
  assert.equal((await driver.sendMessage(params)).error, "pinned_account_unavailable");
  assert.equal(startCalls.length, 1);
});

test("streaming publishes AppHost thought headings, titles, recaps, commentary, revisions, and answers cleanly", async () => {
  let callbacks;
  let ready;
  const started = new Promise((resolve) => { ready = resolve; });
  const { driver, streamUpdates } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior(args) { callbacks = args; ready(); return { streamRequestId: "stream-1" }; },
  });
  const result = driver.sendMessage({
    lane_id: "lane",
    prompt: "test",
    push_events: true,
    verify_identity: true,
    model: "gpt-6-2-thinking",
    reasoning_effort: "max",
  });
  await started;
  const message = (id, content, metadata, extra = {}) => ({
    id, author: { role: "assistant" }, content, metadata, status: "finished_successfully", ...extra,
  });
  const decoded = (msg, isInputMessage = false) => {
    const update = { type: "message", conversationId: "conv-test", message: msg };
    callbacks.onDecodedEvent({ isInputMessage, update });
    // Installed native decoder delivers the very same object, synchronously.
    callbacks.onUpdate(update);
  };
  const thought = (summary, finished = false) => ({
    summary, content: "PRIVATE_THOUGHT_BODY", finished,
  });

  // 1. Input messages never leak; full reasoning (thoughts parts/summary+content, raw_cot, hidden, hide_all recap, analysis) is opened cleanly.
  decoded(message("user-echo", { content_type: "text", parts: ["ECHO"] }), true);
  decoded(message("direct-parts", { content_type: "thoughts", parts: ["Direct thought line"] }, undefined, { status: "finished_successfully" }));
  decoded(message("raw", { content_type: "thoughts", thoughts: [thought("RAW_COT_HEADING", true)] },
    { summary_type: "raw_cot" }));
  decoded(message("hidden", { content_type: "thoughts", thoughts: [thought("HIDDEN_HEADING", true)] },
    { is_visually_hidden_reasoning_group: true }));
  decoded(message("recap-hide", { content_type: "reasoning_recap", content: "Thought for 3 seconds" },
    { reasoning_recap_type: "hide_all" }, { status: "finished_successfully" }));
  decoded({ ...message("analysis", { content_type: "text", parts: ["Full analysis reasoning"] },
    undefined, { status: "finished_successfully" }), channel: "analysis" });

  // 2. Multi-step thoughts: mutable update -> finish. The paired callback
  // receives the same object; an independent update must not be suppressed.
  decoded(message("think", {
    content_type: "thoughts",
    thoughts: [thought("Step 1 heading"), thought("Checking")],
  }, { is_visually_hidden_from_conversation: true }, { status: "in_progress" }));
  callbacks.onUpdate({ type: "message", conversationId: "conv-test",
    message: message("think", { content_type: "thoughts",
      thoughts: [thought("Step 1 heading"), thought("Checking files", true)] },
      undefined, { status: "in_progress" }) });

  decoded(message("think", {
    content_type: "thoughts",
    thoughts: [
      thought("Step 1 heading"),
      thought("Checking files", true),
      { summary: "Reviewing changes", chunks: ["Line A\n", "Line B"], finished: true },
    ],
  }));
  decoded(message("titled", { content_type: "thoughts", thoughts: [{ summary: "", content: "" }] },
    { rich_reasoning_titles: ["Reading metadata title"] }, { status: "finished_successfully" }));
  decoded(message("recap", { content_type: "reasoning_recap", content: "Visible recap" },
    undefined, { status: "finished_successfully" }));

  // 3. Commentary preamble kept distinct from final answer + Unicode/whitespace answer revisions.
  decoded(message("pre-1", { content_type: "text", parts: ["Step 1 preamble"] },
    { cot_version: "v5", is_thinking_preamble_message: true }, { channel: "commentary", status: "finished_successfully" }));
  decoded(message("ans-1", { content_type: "text", parts: ["Draft A"] },
    undefined, { channel: "final", status: "in_progress" }));
  decoded(message("ans-1", { content_type: "text", parts: ["Replaced 한국어  text"] },
    undefined, { channel: "final", status: "in_progress" }));
  decoded(message("ans-1", { content_type: "text", parts: ["  Final 한국어 🚀 answer\nLine 2"] },
    undefined, { channel: "final", status: "finished_successfully", end_turn: true }));

  const itemEvents = streamUpdates
    .filter((x) => x.kind === "item_upsert")
    .map((x) => [x.lane_id, x.item_id, x.item_kind, x.text, x.committed]);
  // Before onComplete: only public progress and revisable answer snapshots.
  assert.deepEqual(itemEvents, [
    ["lane", "thought:direct-parts", "reasoning_summary", "Direct thought line", true],
    ["lane", "analysis:analysis", "reasoning_summary", "Full analysis reasoning", true],
    ["lane", "thought:think:1", "reasoning_summary", "**Step 1 heading**\nPRIVATE_THOUGHT_BODY", true],
    ["lane", "thought:think:2", "reasoning_summary", "**Checking files**\nPRIVATE_THOUGHT_BODY", true],
    ["lane", "thought:think:3", "reasoning_summary", "**Reviewing changes**\nLine A\nLine B", true],
    ["lane", "title:titled:0", "reasoning_summary", "Reading metadata title", true],
    ["lane", "recap:recap", "reasoning_summary", "Visible recap", true],
    ["lane", "commentary:pre-1", "commentary", "Step 1 preamble", true],
    ["lane", "answer:live", "answer", "Draft A", false],
    ["lane", "answer:live", "answer", "Replaced 한국어  text", false],
    ["lane", "answer:live", "answer", "  Final 한국어 🚀 answer\nLine 2", false],
  ]);

  callbacks.onComplete({ reason: "done" });
  const settled = await result;
  assert.equal(settled.state, "settled");
  assert.equal(settled.account_id, "acc-1");
  assert.ok(!JSON.stringify(settled).includes("ECHO"));
  assert.ok(!JSON.stringify(settled).includes("DUPLICATE_ON_UPDATE"));
  assert.equal(settled.assistant_text, "  Final 한국어 🚀 answer\nLine 2");
  assert.deepEqual(
    JSON.parse(JSON.stringify(settled.items)).map((x) => [x.kind, x.text]),
    [
      ["reasoning_summary", "Direct thought line"],
      ["reasoning_summary", "Full analysis reasoning"],
      ["reasoning_summary", "**Step 1 heading**\nPRIVATE_THOUGHT_BODY"],
      ["reasoning_summary", "**Checking files**\nPRIVATE_THOUGHT_BODY"],
      ["reasoning_summary", "**Reviewing changes**\nLine A\nLine B"],
      ["reasoning_summary", "Reading metadata title"],
      ["reasoning_summary", "Visible recap"],
      ["commentary", "Step 1 preamble"],
      ["answer", "  Final 한국어 🚀 answer\nLine 2"],
    ]
  );

  // Non-streaming push_events:false yields identical normalized items and deduplicates MCP progress.
  let nonStreamCallbacks;
  const nonStreamEnv = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior(args) {
      nonStreamCallbacks = args;
      assert.deepEqual(JSON.parse(JSON.stringify(args.request.supported_encodings)), ["v1"]);
      assert.equal(args.request.local_function_names, undefined);
      return { streamRequestId: "stream-2" };
    },
  });
  const nsPromise = nonStreamEnv.driver.sendMessage({
    lane_id: "lane-ns",
    prompt: "test",
    push_events: false,
    wait_ms: 5000,
  });
  await new Promise((r) => setTimeout(r, 10));
  nonStreamCallbacks.onDecodedEvent({
    update: { type: "message", conversationId: "conv-ns", message: message("t1", { content_type: "thoughts", thoughts: [thought("Thinking step", true)] }) },
  });
  nonStreamCallbacks.onDecodedEvent({
    update: {
      type: "message",
      conversationId: "conv-ns",
      message: { id: "mcp1", author: { role: "assistant" }, recipient: "TermuxShell.termux_shell", content: { text: "{\"command\":\"ls\"}" }, status: "finished_successfully" },
    },
  });
  nonStreamCallbacks.onDecodedEvent({
    update: {
      type: "message",
      conversationId: "conv-ns",
      message: { id: "mcp1", author: { role: "assistant" }, recipient: "TermuxShell.termux_shell", content: { text: "{\"command\":\"ls\"}" }, status: "finished_successfully" },
    },
  });
  nonStreamCallbacks.onDecodedEvent({
    update: { type: "message", conversationId: "conv-ns", message: message("a1", { content_type: "text", parts: ["Final NS"] }, undefined, { status: "finished_successfully" }) },
  });
  nonStreamCallbacks.onComplete({ reason: "done" });
  const nsSettled = await nsPromise;
  assert.deepEqual(JSON.parse(JSON.stringify(nsSettled.items)), [
    { id: "thought:t1:1", kind: "reasoning_summary", text: "**Thinking step**\nPRIVATE_THOUGHT_BODY" },
    { id: "mcp:mcp1", kind: "reasoning_summary", text: "Running TermuxShell.termux_shell" },
    { id: "answer:a1", kind: "answer", text: "Final NS" },
  ]);
  assert.equal(nonStreamEnv.streamUpdates.length, 0);
});

test("MCP single-turn preserves developer role, one-turn metadata, hidden user preamble, and rejects legacy tool role", async () => {
  const apiHits = [];
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: () => { apiHits.push("GET /me"); return { account_id: "acc-mcp" }; } },
      "GET /backend-api/conversation/conv-mcp-1": { status: 200, body: { current_node: "ans-mcp-1", mapping: {
        "ans-mcp-1": { id: "ans-mcp-1", parent: null, message: { id: "ans-mcp-1", author: { role: "assistant" },
          status: "finished_successfully", end_turn: true, channel: "final", content: { content_type: "text", parts: ["Single turn complete"] } } }
      } } },
    },
    completionBehavior(args) {
      queueMicrotask(() => {
        args.onDecodedEvent({
          update: {
            type: "message",
            conversationId: "conv-mcp-1",
            message: {
              id: "ans-mcp-1",
              author: { role: "assistant" },
              recipient: "all",
              channel: "final",
              status: "finished_successfully",
              end_turn: true,
              content: { content_type: "text", parts: ["Single turn complete"] },
            },
          },
        });
        args.onComplete({ reason: "done" });
      });
      return { streamRequestId: "stream-mcp-1" };
    },
  });

  const first = await env.driver.sendMessage({
    model: "gpt-6-2-thinking",
    reasoning_effort: "high",
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: "root-1",
      messages: [
        { id: "dev-1", role: "developer", parts: ["Developer rule"] },
        { id: "pre-1", role: "user", hidden: true, parts: ["<environment_context><cwd>/repo</cwd></environment_context>"] },
        { id: "usr-1", role: "user", parts: ["Run git status"] },
        { id: "inst-1", role: "developer", one_turn: true, parts: ["[Termux MCP Single-Turn Execution Mode]"] },
      ],
    },
  });
  assert.equal(first.state, "settled");
  assert.equal(first.chat_id, "conv-mcp-1");
  assert.equal(first.message_id, "ans-mcp-1");
  assert.equal(first.remote_head, undefined);
  assert.equal(first.assistant_text, "Single turn complete");

  const req = env.startCalls[0].request;
  assert.equal(req.local_function_names, undefined);
  assert.equal(req.local_function_signatures, undefined);
  const [dev, hiddenPreamble, user, oneTurn] = req.messages;
  assert.equal(dev.author.role, "developer");
  assert.equal(dev.metadata.is_visually_hidden_from_conversation, true);
  assert.equal(dev.metadata.exclude_after_next_user_message, undefined);
  assert.equal(hiddenPreamble.author.role, "user");
  assert.equal(hiddenPreamble.metadata.is_visually_hidden_from_conversation, true);
  assert.equal(user.author.role, "user");
  assert.equal(user.metadata?.is_visually_hidden_from_conversation, undefined);
  assert.equal(oneTurn.author.role, "developer");
  assert.equal(oneTurn.metadata.exclude_after_next_user_message, true);

  // Follow-up turn reuses cached /me (zero extra GET /me) and continues from remote_head.
  const second = await env.driver.sendMessage({
    chat_id: first.chat_id,
    expected_account_id: first.account_id,
    model: "gpt-6-2-thinking",
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: "ans-mcp-1", // supplied by the authoritative graph fixture
      messages: [{ id: "usr-2", role: "user", parts: ["Follow up"] }],
    },
  });
  assert.equal(second.state, "settled");
  assert.deepEqual(apiHits, ["GET /me"]);
  assert.equal(env.startCalls[1].request.parent_message_id, "ans-mcp-1");

  // Legacy role:"tool" wire messages are rejected cleanly in MCP single-turn mode.
  const bad = await env.driver.sendMessage({
    model: "gpt-6-2-thinking",
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: "root-2",
      messages: [{ id: "t-1", role: "tool", parts: ["out"], binding: { message_id: "m1", recipient: "local.exec" } }],
    },
  });
  assert.equal(bad.state, "rejected");
  assert.equal(bad.error, "native_input_unsupported");
});

test("MCP single-turn resolves native account pin and rejects chat identity switch", async () => {
  for (const verifiedAccounts of [["workspace"], [], ["personal", "workspace"]]) {
    const env = createMockEnv({
      apiMap: {
        "GET /backend-api/me": {
          status: 200,
          body: (opts) => {
            const expected = opts.headers?.["X-OpenAI-Expected-Account-Id"];
            return !expected || verifiedAccounts.includes(expected)
              ? { id: "authenticated-user" }
              : { error: "account_changed" };
          },
        },
        "GET /backend-api/accounts/check/v4-2023-04-27": {
          status: 200,
          body: {
            account_ordering: ["personal", "workspace"],
            accounts: {
              personal: { account: { account_id: "personal" } },
              workspace: { account: { account_id: "workspace" } },
            },
          },
        },
      },
      completionBehavior(args) {
        queueMicrotask(() => {
          args.onDecodedEvent({
            update: {
              type: "message",
              conversationId: "conv-pin-1",
              message: {
                id: "ans-pin-1",
                author: { role: "assistant" },
                recipient: "all",
                channel: "final",
                status: "finished_successfully",
                end_turn: true,
                content: { content_type: "text", parts: ["Pinned OK"] },
              },
            },
          });
          args.onComplete({ reason: "done" });
        });
        return { streamRequestId: "stream-pin" };
      },
    });
    const res = await env.driver.sendMessage({
      verify_identity: true,
      model: "gpt-6-2-thinking",
      wait_ms: 1000,
      native_candidate: {
        parent_message_id: "root",
        messages: [{ id: "u-pin", role: "user", parts: ["hello"] }],
      },
    });
    if (verifiedAccounts.length === 1) {
      assert.equal(res.state, "settled");
      assert.equal(res.account_id, "workspace");
      assert.equal(env.startCalls[0].expectedAccountId, "workspace");
    } else {
      assert.equal(res.error, "pinned_account_unavailable");
      assert.equal(env.startCalls.length, 0);
    }
  }

  const switched = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/conv-expected": { status: 200, body: { current_node: "p-1", mapping: {
        "p-1": { id: "p-1", parent: null, message: { id: "p-1", author: { role: "assistant" },
          status: "finished_successfully", end_turn: true, channel: "final", content: { content_type: "text", parts: ["Prior answer"] } } }
      } } },
    },
    completionBehavior(args) {
      queueMicrotask(() => {
        args.onDecodedEvent({ update: { type: "message", conversationId: "wrong-chat" } });
        args.onComplete({ reason: "done" });
      });
      return { streamRequestId: "stream-switch" };
    },
  });
  const res = await switched.driver.sendMessage({
    chat_id: "conv-expected",
    expected_account_id: "acc-1",
    model: "gpt-6-2-thinking",
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: "p-1",
      messages: [{ id: "u-sw", role: "user", parts: ["hi"] }],
    },
  });
  assert.equal(res.error, "native_chat_changed");
});

test("temporary chats and project-only memory_scope work on createProject", async () => {
  let createdBody = null;
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-temp" } },
      "POST /backend-api/projects": {
        status: 200,
        body: (opts) => {
          createdBody = JSON.parse(opts.body);
          return { gizmo: { id: "g-p-util", memory_scope: createdBody.memory_scope, display: { name: createdBody.name } } };
        },
      },
    },
    completionBehavior(args) {
      queueMicrotask(() => {
        args.onDecodedEvent({
          update: {
            type: "message",
            conversationId: "conv-temp-1",
            message: {
              id: "ans-temp",
              author: { role: "assistant" },
              recipient: "all",
              channel: "final",
              status: "finished_successfully",
              end_turn: true,
              content: { content_type: "text", parts: ["Short Title"] },
            },
          },
        });
        args.onComplete({ reason: "done" });
      });
      return { streamRequestId: "stream-temp" };
    },
  });
  const res = await env.driver.sendMessage({
    model: "gpt-6-2-instant",
    temporary: true,
    project_id: "g-p-should-be-omitted",
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: "root",
      messages: [{ id: "u-temp", role: "user", parts: ["Generate a title"] }],
    },
  });
  assert.equal(res.state, "settled");
  assert.equal(res.assistant_text, "Short Title");
  const req = env.startCalls[0].request;
  assert.equal(req.history_and_training_disabled, true);
  assert.equal(req.is_do_not_remember, true);
  assert.equal(req.gizmo_id, undefined);

  const proj = await env.driver.createProject({ name: "Codex Utility", memory_scope: "project_v2" });
  assert.equal(proj.state, "ok");
  assert.equal(proj.project_id, "g-p-util");
  assert.equal(proj.memory_scope, "project_v2");
  assert.equal(createdBody.memory_scope, "project_v2");
});

test("live eligible snapshots grow before completion and retain revised settled answers", async () => {
  let callbacks, ready;
  const started = new Promise((resolve) => { ready = resolve; });
  const { driver, streamUpdates } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior(args) { callbacks = args; ready(); return { streamRequestId: "live" }; },
  });
  const pending = driver.sendMessage({ lane_id: "live", prompt: "test", push_events: true });
  await started;
  const update = (id, channel, text, status = "in_progress") => callbacks.onDecodedEvent({
    update: {
      type: "message",
      conversationId: "live-chat",
      message: {
        id,
        author: { role: "assistant" },
        channel,
        status,
        content: { content_type: "text", parts: [text] },
      },
    },
  });
  for (const text of ["Look", "Looking", "Looking now"]) update("r", "analysis", text);
  update("r", "analysis", "Looking now", "finished_successfully");
  for (const text of ["한", "한국어", "한국어 🚀"]) update("a", "final", text);
  const live = streamUpdates.filter((e) => e.streamable && !e.committed);
  assert.deepEqual(live.filter((e) => e.item_kind === "reasoning_summary").map((e) => e.text), ["Looking", "Looking now"]);
  assert.deepEqual(live.filter((e) => e.item_kind === "answer").map((e) => e.text), ["한", "한국어", "한국어 🚀"]);
  update("a", "final", "rewritten", "finished_successfully");
  callbacks.onComplete({ reason: "done", usage: { input_tokens: 12, output_tokens: 3 } });
  const settled = await pending;
  assert.equal(settled.assistant_text, "rewritten");
  assert.equal(settled.items.find((item) => item.kind === "answer").text, "rewritten");
  assert.ok(streamUpdates.some((event) => event.committed && event.item_kind === "answer" && event.text === "rewritten"));
  assert.equal(settled.usage.total_tokens, 15);
});

test("Retry-After propagates and rejects subsequent dispatches without replay until expiry", async () => {
  let count = 0;
  const { driver, startCalls } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior(args) {
      count += 1;
      if (count === 1) {
        args.onError({ responseStatus: 429, error: "Too Many Requests", responseHeaders: { "Retry-After": "30" } });
      } else {
        args.onComplete({ reason: "done" });
      }
      return { streamRequestId: `rl-${count}` };
    },
  });
  const failed = await driver.sendMessage({ prompt: "test", lane_id: "p1", push_events: true });
  assert.equal(failed.state, "unknown");
  assert.equal(failed.error, "backend_http_429");
  assert.equal(failed.retry_after, "30");
  const blocked = await driver.sendMessage({ prompt: "test", lane_id: "p2", push_events: true });
  assert.equal(blocked.state, "rejected");
  assert.equal(blocked.error, "backend_http_429");
  assert.ok(Number(blocked.retry_after) > 0);
  assert.equal(startCalls.length, 1);
});

test("HTTP 429 without Retry-After header enforces default cooldown across readChat and observeChat without false settlement", async () => {
  let readCalls = 0;
  const { driver } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/c-rl": {
        status: 429,
        body: () => {
          readCalls += 1;
          return { detail: "Too many requests" };
        },
      },
      "GET /backend-api/conversation/c-rl/stream_status": {
        status: 429,
        body: () => {
          readCalls += 1;
          return { detail: "Too many requests" };
        },
      },
    },
  });
  const first = await driver.readChat({ chat_id: "c-rl", limit: 1 });
  assert.equal(first.state, "error");
  assert.equal(first.error, "backend_http_429");
  assert.equal(first.retry_after, "60");
  assert.equal(readCalls, 1);

  // Subsequent readChat and observeChat must short-circuit locally without hitting backend-api,
  // and observeChat must return error (never false "settled").
  const second = await driver.readChat({ chat_id: "c-rl", limit: 1 });
  assert.equal(second.state, "error");
  assert.equal(second.error, "backend_http_429");
  assert.ok(Number(second.retry_after) > 0);

  const obs = await driver.observeChat({ chat_id: "c-rl" });
  assert.equal(obs.state, "unknown");
  assert.equal(obs.error, "backend_http_429");
  assert.ok(Number(obs.retry_after) > 0);
  assert.equal(readCalls, 1, "cooldown must block subsequent backend-api reads");

  const sendDuringCooldown = await driver.sendMessage({
    prompt: "hello",
    expected_account_id: "acc-1",
    lane_id: "send-rl-1",
    push_events: true,
  });
  assert.equal(sendDuringCooldown.state, "rejected");
  assert.equal(sendDuringCooldown.error, "backend_http_429");
  assert.ok(Number(sendDuringCooldown.retry_after) > 0);
});

test("resumed extension after early commit reuses one ext item instead of duplicating chunks", async () => {
  const { driver } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior({ onDecodedEvent, onComplete }) {
      const emit = (msg) => onDecodedEvent({
        update: { type: "message", conversationId: "ext-chat", message: msg },
      });
      // Initial chunk of msg-1, early-committed by an intervening commentary message (promoteInterimAnswer=true).
      emit({
        id: "msg-1",
        author: { role: "assistant" },
        channel: "final",
        status: "in_progress",
        content: { content_type: "text", parts: ["Part 1."] },
      });
      emit({
        id: "commentary-1",
        author: { role: "assistant" },
        channel: "commentary",
        status: "finished_successfully",
        end_turn: false,
        content: { content_type: "text", parts: ["Checking details..."] },
      });
      // msg-1 resumes streaming across multiple in_progress snapshots then finishes.
      for (const tail of ["Part 2", "Part 2 grows", "Part 2 grows completely."]) {
        emit({
          id: "msg-1",
          author: { role: "assistant" },
          channel: "final",
          status: "in_progress",
          content: { content_type: "text", parts: [`Part 1.\n${tail}`] },
        });
      }
      emit({
        id: "msg-1",
        author: { role: "assistant" },
        channel: "final",
        status: "finished_successfully",
        end_turn: true,
        content: { content_type: "text", parts: ["Part 1.\nPart 2 grows completely."] },
      });
      onComplete({ reason: "done" });
      return { streamRequestId: "ext-1" };
    },
  });
  const settled = await driver.sendMessage({ lane_id: "ext-lane", prompt: "go", push_events: true });
  assert.equal(settled.state, "settled");
  const visible = settled.items.filter((i) => i.kind === "answer" || i.kind === "commentary");
  assert.equal(visible.length, 2, `expected 2 items (commentary + single complete final answer), got ${visible.length}`);
  assert.equal(visible[0].kind, "commentary");
  assert.equal(visible[0].text, "Checking details...");
  assert.equal(visible[1].kind, "answer");
  assert.equal(visible[1].text, "Part 1.\nPart 2 grows completely.");
});

test("continuation syncs advanced ChatGPT App current_node and surfaces missed turns as commentary", async () => {
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/chat-sync": {
        status: 200,
        body: {
          current_node: "app-asst-3",
          gizmo_id: "g-p-codex",
          mapping: {
            root: { id: "root", parent: null, message: null },
            "codex-asst-2": {
              id: "codex-asst-2",
              parent: "root",
              message: { id: "codex-asst-2", author: { role: "assistant" }, content: { content_type: "text", parts: ["Turn 2 reply"] } },
            },
            "app-user-3": {
              id: "app-user-3",
              parent: "codex-asst-2",
              message: { id: "app-user-3", author: { role: "user" }, content: { content_type: "text", parts: ["Continued from phone"] } },
            },
            "app-asst-3": {
              id: "app-asst-3",
              parent: "app-user-3",
              message: { id: "app-asst-3", author: { role: "assistant" }, status: "finished_successfully", end_turn: true, content: { content_type: "text", parts: ["Phone reply done"] } },
            },
          },
        },
      },
    },
    completionBehavior({ onDecodedEvent, onComplete }) {
      onDecodedEvent({
        update: {
          type: "message",
          conversationId: "chat-sync",
          message: {
            id: "codex-asst-4",
            author: { role: "assistant" },
            channel: "final",
            status: "finished_successfully",
            end_turn: true,
            content: { content_type: "text", parts: ["Turn 4 using phone context"] },
          },
        },
      });
      onComplete({ reason: "done" });
      return { streamRequestId: "sync-4" };
    },
  });
  const res = await env.driver.sendMessage({
    lane_id: "sync-lane",
    chat_id: "chat-sync",
    project_id: "g-p-codex",
    push_events: true,
    native_candidate: {
      parent_message_id: "codex-asst-2",
      messages: [{ id: "u4", role: "user", parts: ["Now continue in TUI"] }],
    },
  });
  assert.equal(res.state, "settled");
  // Must attach Turn 4 onto app-asst-3 (NOT fork off codex-asst-2!)
  assert.equal(env.startCalls[0].request.parent_message_id, "app-asst-3");
  assert.equal(res.message_id, "codex-asst-4");
  assert.equal(res.remote_head, undefined);
  const syncItem = res.items.find((i) => i.kind === "commentary" && i.id.startsWith("sync:"));
  assert.ok(syncItem, "expected commentary sync item for missed ChatGPT App turn");
  assert.match(syncItem.text, /Continued from phone/);
  assert.match(syncItem.text, /Phone reply done/);
});

test("one conversation fetch serves concurrent reads and read admission fails fast at the burst and minute limits", async () => {
  let time = 100_000;
  let fetches = 0;
  const { driver } = createMockEnv({
    now: () => time,
    afterBackendCall: () => { fetches++; },
    apiMap: {
      "GET /backend-api/conversation/original": { status: 200, body: { mapping: {}, title: "Original" } },
      "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } },
    },
  });
  const reads = await Promise.all([driver.readChat({chat_id: "original", limit: 1}),
    driver.readChat({chat_id: "original", limit: 2})]);
  assert.deepEqual(reads.map(read => read.state), ["ok", "ok"]);
  assert.equal(fetches, 1);
  for (let index = 0; index < 4; index++) await driver.readChat({ chat_id: "original" });
  assert.equal(fetches, 5);
  const burst = await driver.readChat({ chat_id: "original" });
  assert.equal(burst.error, "local_rate_limit");
  assert.equal(burst.retry_after, "2");
  assert.equal(fetches, 5);

  for (let index = 0; index < 20; index++) {
    time += 2000;
    assert.equal((await driver.readChat({ chat_id: "original" })).state, "ok");
  }
  time += 2000;
  const minute = await driver.readChat({ chat_id: "original" });
  assert.equal(minute.error, "local_rate_limit");
  assert.equal(minute.retry_after, "18");
  assert.equal(fetches, 25);
  const status = await driver.status({ account_only: true });
  assert.equal(status.auth_state, "authenticated");
  assert.equal(status.rate_limiter.read.rejected, 2);
  assert.equal(fetches, 26);
  time += 18000;
  assert.equal((await driver.readChat({ chat_id: "original" })).state, "ok");
});

test("fresh project pagination can use a full read-token refill after connector discovery", async () => {
  let time = 100_000;
  let reads = 0;
  const page = "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0";
  const {driver} = createMockEnv({
    now: () => time,
    afterBackendCall: () => { reads++; },
    apiMap: {
      [page]: { status: 200, body: { items: [{ id: "p1", name: "Codex" }], cursor: "page2" } },
      [page + "&cursor=page2"]: { status: 200, body: { items: [{ id: "p2", name: "codex" }], cursor: null } },
      [page + "&cursor=bad"]: { status: 200, body: { unexpected: [] } },
      "GET /backend-api/conversation/prior": { status: 200, body: { mapping: {}, title: "Prior" } },
      "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } },
    },
  });
  // Prior reads have fully consumed the read burst.
  for (let i=0; i<5; i++) assert.equal((await driver.readChat({chat_id:"prior"})).state, "ok");
  const first = driver.listProjects({limit:100});
  setTimeout(() => { time += 2000; }, 10);
  const p1 = await first;
  assert.equal(p1.state, "ok");
  assert.equal(p1.next_cursor, "page2");
  const next = driver.listProjects({limit:100,cursor:p1.next_cursor});
  setTimeout(() => { time += 2000; }, 10);
  const p2 = await next;
  assert.equal(p2.state, "ok");
  assert.equal(p2.projects[0].name, "codex");
  assert.equal(p2.next_cursor, null);
  assert.equal(reads, 7);
  time += 2000;
  assert.equal((await driver.listProjects({cursor:"bad"})).error,"project_list_invalid");
});

test("send admission enforces burst and minute without optional consumer callbacks", async () => {
  let time = 100_000;

  const {driver, startCalls} = createMockEnv({
    now: () => time,

    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
  });
  const send = () => driver.sendMessage({ prompt: "test", wait_ms: 1000 });
  for (let index = 0; index < 3; index++) assert.equal((await send()).state, "settled");
  const burst = await send();
  assert.equal(burst.error, "local_rate_limit");
  assert.equal(burst.retry_after, "5");
  assert.equal(startCalls.length, 3);
  for (let index = 0; index < 7; index++) {
    time += 5000;
    assert.equal((await send()).state, "settled");
  }
  time += 5000;
  const minute = await send();
  assert.equal(minute.error, "local_rate_limit");
  assert.equal(minute.retry_after, "20");
  assert.equal(startCalls.length, 10);

});

test("pinned project metadata uses one direct read and account checks expire after 30 seconds", async () => {
  let time = 100_000;
  let checks = 0;
  let projects = 0;
  const {driver} = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/gizmos/g-p-fixture": { status: 200, body: () => {
        projects++;
        return { gizmo: { gizmo: { id: "g-p-fixture", display: { name: "Fixture" } } } };
      }},
      "GET /backend-api/accounts/check/v4-2023-04-27": { status: 200, body: () => {
        checks++;
        return {accounts: {fixture: {account: {account_id: "fixture"}}}, account_ordering: ["fixture"]};
      }},
    },
  });
  const project = await driver.readProject({ project_id: "g-p-fixture", metadata_only: true });
  assert.equal(project.state, "ok");
  assert.equal(project.name, "Fixture");
  assert.equal(projects, 1);
  await driver.listConnectors({ include_details: false });
  time += 10000;
  await driver.listConnectors({ include_details: false });
  assert.equal(checks, 1);
  time += 20000;
  await driver.listConnectors({ include_details: false });
  assert.equal(checks, 2);
});

test("read admission paces brief partial-token shortage once, tracks waited, and enforces waiter cap", async () => {
  let time = 100_000;
  let fetches = 0;
  const { driver } = createMockEnv({
    now: () => time,
    afterBackendCall: () => { fetches++; },
    apiMap: {
      "GET /backend-api/conversation/p1": { status: 200, body: { mapping: {}, title: "P1" } },
      "GET /backend-api/conversation/p2": { status: 200, body: { mapping: {}, title: "P2" } },
      "GET /backend-api/conversation/p3": { status: 200, body: { mapping: {}, title: "P3" } },
      "GET /backend-api/conversation/p4": { status: 200, body: { mapping: {}, title: "P4" } },
      "GET /backend-api/conversation/p5": { status: 200, body: { mapping: {}, title: "P5" } },
      "GET /backend-api/conversation/p6": { status: 200, body: { mapping: {}, title: "P6" } },
      "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } },
    },
  });
  // Drain the 5-token read burst.
  for (let i = 0; i < 5; i++) {
    assert.equal((await driver.readChat({ chat_id: "p1" })).state, "ok");
  }
  assert.equal(fetches, 5);

  // Advance clock by 1950ms so 50ms shortage remains (<= 1500ms pace window).
  time += 1950;
  const pacedPromise = driver.readChat({ chat_id: "p2" });
  // Advance virtual clock before the 50ms timer completes so re-take succeeds.
  setTimeout(() => { time += 100; }, 10);
  const paced = await pacedPromise;
  assert.equal(paced.state, "ok", JSON.stringify(paced));
  assert.equal(fetches, 6);

  const st1 = await driver.status({ account_only: true });
  assert.equal(st1.rate_limiter.read.waited, 1);
  assert.equal(st1.rate_limiter.read.rejected, 0);

  // Concurrent waiter cap (< 4): 5 distinct reads arriving at 100ms shortage ->
  // first 4 enter wait queue, 5th fails fast immediately without waiting.
  time += 1900;
  const burstPromises = ["p2", "p3", "p4", "p5", "p6"].map((cid) =>
    driver.readChat({ chat_id: cid })
  );
  // Advance time enough for only 1 token when waiters wake.
  setTimeout(() => { time += 150; }, 15);
  const results = await Promise.all(burstPromises);
  assert.ok(
    results.some((r) => r.state === "error" && r.error === "local_rate_limit"),
    "excess waiters must fail fast with local_rate_limit"
  );
  const st2 = await driver.status({ account_only: true });
  assert.equal(st2.rate_limiter.read.waited, 5, "only 4 new waiters should be admitted");
  assert.ok(st2.rate_limiter.read.rejected >= 1);
});

test("stopGeneration during send pacing cancels before stream dispatch and consumes no send token", async () => {
  let time = 100_000;
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
  });
  for (let i = 0; i < 3; i++) {
    assert.equal(
      (await driver.sendMessage({ prompt: `s${i}`, lane_id: `lane-s-${i}`, wait_ms: 1000 })).state,
      "settled",
    );
  }
  assert.equal(startCalls.length, 3);

  // Advance 4920ms so 80ms shortage remains (<= 1500ms pace window).
  time += 4920;
  const sendPromise = driver.sendMessage({
    prompt: "cancel-during-pace",
    lane_id: "lane-cancel-pace",
    wait_ms: 1000,
  });
  // Trigger stop while sendMessage is awaiting sendBudget.acquire().
  setTimeout(async () => {
    await driver.stopGeneration({ lane_id: "lane-cancel-pace" });
    time += 120;
  }, 15);
  const res = await sendPromise;
  assert.equal(res.state, "rejected", JSON.stringify(res));
  assert.equal(res.executed, false);
  assert.equal(startCalls.length, 3, "cancelled paced send must not start completion stream");

  // Token was NOT consumed by the cancelled send, so a fresh send now succeeds immediately!
  const after = await driver.sendMessage({
    prompt: "after-cancel",
    lane_id: "lane-after-cancel",
    wait_ms: 1000,
  });
  assert.equal(after.state, "settled", JSON.stringify(after));
  assert.equal(startCalls.length, 4);
});

test("historical send admission and async 429 are lane outcomes, not chat readiness", async () => {
  let time = 100_000;
  let remoteStatus = "COMPLETE";
  let callback;
  let streamReads = 0;
  let hold = false;
  const chat = "conv-rate-history";
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } },
      [`GET /backend-api/conversation/${chat}`]: {
        status: 200, body: { title: "Fixture", current_node: "n1", mapping: {
          n1: { parent: null, message: { id: "m1", author: { role: "user" },
            content: { content_type: "text", parts: ["Prior turn"] } } }
        } },
      },
      [`GET /backend-api/conversation/${chat}/stream_status`]: {
        status: 200, body: () => { streamReads++; return { status: remoteStatus }; },
      },
    },
    completionBehavior(args) {
      callback = args;
      if (!hold) {
        args.onUpdate({ type:"message", conversationId: args.request.conversation_id || `fresh-${startCalls.length}`,
          message:{id:"completed-empty",author:{role:"assistant"},status:"finished_successfully",
            end_turn:true,channel:"final",content:{content_type:"text",parts:[""]}} });
        args.onComplete({ reason: "done" });
      }
      return { streamRequestId: "stream-history" };
    },
  });
  for (let i = 0; i < 3; i++) {
    assert.equal((await driver.sendMessage({ prompt: "burst", lane_id: `burst-${i}`, wait_ms: 10 })).state, "settled");
  }
  const rejected = await driver.sendMessage({ chat_id: chat, lane_id: "rejected", prompt: "retry", wait_ms: 10 });
  assert.equal(rejected.error, "local_rate_limit");
  assert.equal(startCalls.length, 3);
  const history = await driver.observeChat({ chat_id: chat, lane_id: "rejected", local_only: true });
  assert.equal(history.error, "local_rate_limit");
  assert.equal(history.state, "rejected");
  assert.equal(history.executed, false);
  time += 6000;
  remoteStatus = "IS_STREAMING";
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "busy");
  remoteStatus = "COMPLETE";
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "ready");
  assert.equal(streamReads, 2, "must consult the current stream rather than the terminal error");
  time += 6000;
  hold = true;
  const accepted = await driver.sendMessage({ chat_id: chat, lane_id: "accepted", prompt: "retry", wait_ms: 0 });
  assert.equal(accepted.state, "in_progress");
  assert.equal(startCalls.length, 4);
  callback.onError({ responseStatus: 429, message: "rate limited", responseHeaders: { "Retry-After": "5" } });
  for (let i = 0; i < 3; i++) {
    const terminal = await driver.observeChat({ lane_id: "accepted", chat_id: chat, local_only: true });
    assert.equal(terminal.error, "backend_http_429");
    assert.equal(terminal.state, "unknown");
    assert.notEqual(terminal.executed, false);
  }
  time += 6000;
  const attached = await driver.observeChat({ chat_id: chat, local_only: true });
  assert.equal(attached.state, "unknown");
  assert.equal(attached.error, "response_pending_unknown");
  assert.equal(attached.lane_id, undefined);
  assert.equal(attached.chat_id, chat);
  assert.equal((await driver.observeChat({ chat_id: chat, lane_id: "missing", local_only: true })).state, "not_found");
  assert.equal((await driver.observeChat({ chat_id: "untracked-chat", local_only: true })).state, "not_found");
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "unknown");
  hold = false;
  time += 6000;
  assert.equal((await driver.sendMessage({ chat_id: chat, lane_id: "successor", prompt: "resume", wait_ms: 10 })).state, "rejected");
  assert.equal(startCalls.length, 4, "unknown original effect must fence its successor");
});

test("stop remains in progress for pending handle and rejected owner stop", async () => {
  let releaseHandle;
  let entered;
  const enteredStream = new Promise(resolve => { entered = resolve; });
  const handle = new Promise(resolve => { releaseHandle = resolve; });
  let allowStop = false;
  let callbacks;
  const { driver, stopCalls, cancelCalls } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
    completionBehavior(args) {
      callbacks = args;
      args.onUpdate({ conversationId: "conv-stop-confirm" });
      entered();
      return handle;
    },
    stopBehavior() {
      if (!allowStop) throw new Error("stop rejected by owner");
    },
  });
  const send = driver.sendMessage({ lane_id: "lane-stop-confirm", prompt: "long turn", wait_ms: 0 });
  await enteredStream;
  const stop = () => driver.stopGeneration({ lane_id: "lane-stop-confirm", chat_id: "conv-stop-confirm" });
  const observe = () => driver.observeChat({ lane_id: "lane-stop-confirm", chat_id: "conv-stop-confirm", local_only: true });
  assert.equal((await stop()).state, "in_progress");
  assert.equal((await observe()).state, "in_progress");
  assert.equal(stopCalls.length, 0);
  releaseHandle({ streamRequestId: "stream-stop-confirm" });
  assert.equal((await send).state, "in_progress");
  assert.equal(stopCalls.length, 1);
  assert.equal(cancelCalls.length, 0);
  assert.equal((await observe()).state, "in_progress");
  assert.equal((await stop()).state, "in_progress");
  allowStop = true;
  assert.equal((await stop()).state, "in_progress");
  assert.equal((await observe()).state, "in_progress");
  assert.deepEqual(cancelCalls, []);
  callbacks.onUpdate({ type: "message", conversationId: "conv-stop-confirm", message: {
    id: "final", author: { role: "assistant" }, channel: "final",
    status: "finished_successfully", end_turn: true,
    content: { content_type: "text", parts: ["completed despite stop request"] }
  } });
  callbacks.onComplete({ reason: "done" });
  const confirmed = await observe();
  assert.equal(confirmed.state, "settled");
  assert.equal(confirmed.assistant_text, "completed despite stop request");
  assert.equal(confirmed.lane_id, "lane-stop-confirm");
  assert.equal(confirmed.chat_id, "conv-stop-confirm");
  assert.equal((await driver.observeChat({ chat_id: "conv-stop-confirm", local_only: true })).state, "not_found");
  assert.deepEqual(cancelCalls, []);
});


test("Phase 2: reclassification to commentary/hidden/empty clears prior answer and sets output_unavailable", async () => {
  for (const [label, sequence, expectText, expectUnavailable] of [
    [
      "final->commentary",
      [
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["DRAFT"] } },
        { id: "m1", author: { role: "assistant" }, channel: "commentary", status: "finished_successfully", content: { content_type: "text", parts: ["PROGRESS"] } },
      ],
      "",
      true,
    ],
    [
      "final->empty",
      [
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["DRAFT"] } },
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: [""] } },
      ],
      "",
      true,
    ],
    [
      "grow-then-shrink",
      [
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "in_progress", content: { content_type: "text", parts: ["Short"] } },
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "in_progress", content: { content_type: "text", parts: ["Short and much longer"] } },
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["Shrunk final"] } },
      ],
      "Shrunk final",
      false,
    ],
    [
      "two-distinct-plus-duplicate-answers",
      [
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["First answer"] } },
        { id: "m2", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["First answer"] } },
        { id: "m3", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["Second answer"] } },
      ],
      "First answer\n\nSecond answer",
      false,
    ],
    [
      "public-summary-is-not-answer",
      [
        { id: "t1", author: { role: "assistant" }, status: "finished_successfully", content: { content_type: "thoughts", thoughts: [{ summary: "Plan", content: "Only summary", finished: true }] } },
      ],
      "",
      true,
    ],
    [
      "mcp-and-recap-only-no-synthetic-answer",
      [
        { id: "r1", author: { role: "assistant" }, status: "finished_successfully", content: { content_type: "reasoning_recap", content: "Worked for 4 seconds" } },
      ],
      "",
      true,
    ],
  ]) {
    const { driver, streamUpdates } = createMockEnv({
      apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
      completionBehavior({ onDecodedEvent, onComplete }) {
        for (const msg of sequence) {
          onDecodedEvent({ update: { type: "message", conversationId: `c-${label}`, message: msg } });
        }
        // Late callback after onComplete must be ignored
        onComplete({ reason: "done" });
        onDecodedEvent({
          update: {
            type: "message",
            conversationId: `c-${label}`,
            message: { id: "late", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["LATE_LEAK"] } },
          },
        });
        return { streamRequestId: `req-${label}` };
      },
    });
    const res = await driver.sendMessage({ lane_id: `lane-${label}`, prompt: "go", push_events: true });
    assert.equal(res.state, "settled", label);
    assert.equal(res.assistant_text, expectText, label);
    assert.equal(Boolean(res.output_unavailable), expectUnavailable, label);
    assert.ok(!JSON.stringify(res).includes("LATE_LEAK"), label);
    const answerUpserts = streamUpdates.filter((e) => e.kind === "item_upsert" && e.item_kind === "answer" && e.committed);
    if (expectText) {
      assert.equal(answerUpserts.length, 1, label);
      assert.equal(answerUpserts[0].text, expectText, label);
      assert.equal(answerUpserts[0].committed, true, label);
    } else {
      assert.equal(answerUpserts.length, 0, label);
    }
  }
});

test("Phase 4: continuation fails closed on GET 503, stale branch, expected_head mismatch, and invalid effort", async () => {
  let completionsStarted = 0;
  const { driver } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/c-503": { status: 503, body: { detail: "upstream down" } },
      "GET /backend-api/conversation/c-fork": {
        status: 200,
        body: {
          current_node: "other-branch-head",
          gizmo_id: "proj-1",
          mapping: {
            root: { id: "root", parent: null, message: null },
            "other-branch-head": {
              id: "other-branch-head",
              parent: "root",
              message: { id: "other-branch-head", author: { role: "assistant" }, content: { content_type: "text", parts: ["forked"] } },
            },
          },
        },
      },
    },
    completionBehavior() {
      completionsStarted++;
      return { streamRequestId: "should-not-run" };
    },
  });

  const res503 = await driver.sendMessage({
    lane_id: "l-503",
    chat_id: "c-503",
    expected_account_id: "acc-1",
    native_candidate: { parent_message_id: "old-parent", messages: [{ id: "u1", role: "user", parts: ["hi"] }] },
  });
  assert.equal(res503.state, "rejected");
  assert.equal(res503.executed, false);
  assert.equal(res503.error, "backend_http_503");

  const resFork = await driver.sendMessage({
    lane_id: "l-fork",
    chat_id: "c-fork",
    expected_account_id: "acc-1",
    project_id: "proj-1",
    native_candidate: { parent_message_id: "missing-ancestor", messages: [{ id: "u2", role: "user", parts: ["hi"] }] },
  });
  assert.equal(resFork.state, "rejected");
  assert.equal(resFork.executed, false);
  assert.equal(resFork.error, "stale_conversation_branch");

  const resHead = await driver.sendMessage({
    lane_id: "l-head",
    chat_id: "c-fork",
    expected_head: "stale-head",
    prompt: "hello",
  });
  assert.equal(resHead.state, "rejected");
  assert.equal(resHead.executed, false);
  assert.equal(resHead.error, "expected_head_mismatch");

  const resEffort = await driver.sendMessage({
    lane_id: "l-eff",
    prompt: "hello",
    model: "gpt-6-2",
    reasoning_effort: "not_a_real_effort",
  });
  assert.equal(resEffort.state, "rejected");
  assert.equal(resEffort.executed, false);
  assert.equal(resEffort.error, "invalid_reasoning_effort");

  assert.equal(completionsStarted, 0);
});

test("Audit fixes: 70k final & revised draft, observeChat strictness, pre-dispatch guards, and cold-boot httpFetch hydration", async () => {
  // 1. Output handling (A): 70,000-char answer succeeds; 70,000-char draft revised to 5 chars succeeds; >1MiB sets remote_settled
  let mode = "long70k";
  const { driver: outDrv } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { id: "u-1", account_id: "acc-1" } },
    },
    completionBehavior({ onDecodedEvent, onComplete }) {
      const cid = `c-${mode}`;
      if (mode === "long70k") {
        onDecodedEvent({
          payload: {
            conversation_id: cid,
            message: {
              id: "m-70k",
              author: { role: "assistant" },
              status: "finished_successfully",
              end_turn: true,
              content: { content_type: "text", parts: ["A".repeat(70000)] },
            },
          },
        });
      } else if (mode === "draftThenShort") {
        onDecodedEvent({
          payload: {
            conversation_id: cid,
            message: {
              id: "m-rev",
              author: { role: "assistant" },
              status: "in_progress",
              content: { content_type: "text", parts: ["X".repeat(1_200_000)] },
            },
          },
        });
        onDecodedEvent({
          payload: {
            conversation_id: cid,
            message: {
              id: "m-rev",
              author: { role: "assistant" },
              status: "finished_successfully",
              end_turn: true,
              content: { content_type: "text", parts: ["FINAL"] },
            },
          },
        });
      } else if (mode === "over1mib") {
        onDecodedEvent({
          payload: {
            conversation_id: cid,
            message: {
              id: "m-big",
              author: { role: "assistant" },
              status: "finished_successfully",
              end_turn: true,
              content: { content_type: "text", parts: ["B".repeat(1_100_000)] },
            },
          },
        });
      }
      onComplete({ reason: "done" });
      return { streamRequestId: `req-${mode}` };
    },
  });

  const res70k = await outDrv.sendMessage({
    lane_id: "l-70k",
    native_candidate: { parent_message_id: "p0", messages: [{ id: "u1", role: "user", parts: ["go"] }] },
    wait_ms: 1000,
  });
  assert.equal(res70k.state, "settled");
  assert.equal(res70k.assistant_text.length, 70000);

  mode = "draftThenShort";
  const resRev = await outDrv.sendMessage({
    lane_id: "l-rev",
    native_candidate: { parent_message_id: "p0", messages: [{ id: "u2", role: "user", parts: ["go"] }] },
    wait_ms: 1000,
  });
  assert.equal(resRev.state, "settled");
  assert.equal(resRev.assistant_text, "FINAL");

  mode = "over1mib";
  const resBig = await outDrv.sendMessage({
    lane_id: "l-big",
    native_candidate: { parent_message_id: "p0", messages: [{ id: "u3", role: "user", parts: ["go"] }] },
    wait_ms: 1000,
  });
  assert.equal(resBig.state, "settled");
  assert.equal(resBig.error, "native_content_bound");
  assert.equal(resBig.output_unavailable, true);
  assert.equal(resBig.remote_head, undefined);

  // 2. observeChat strictness (B) & continuation remote_head / in_progress pre-dispatch guards (D)
  let remoteStatus = "COMPLETE";
  let chatReadStatus = 200;
  let chatBody = {
    title: "T",
    current_node: "a1",
    mapping: {
      a1: {
        parent: null,
        message: { id: "a1", author: { role: "assistant" }, status: "finished_successfully", content: { content_type: "text", parts: ["old answer"] } },
      },
    },
  };
  let started = 0;
  const { driver: obsDrv } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { id: "u-1", account_id: "acc-1" } },
      "GET /backend-api/conversation/c-obs/stream_status": { status: 200, body: () => ({ status: remoteStatus }) },
      "GET /backend-api/conversation/c-obs": { status: () => chatReadStatus, body: () => chatBody },
      "GET /backend-api/conversation/c-nohead": { status: 200, body: { title: "NoHead", mapping: {} } },
      "GET /backend-api/conversation/c-busy": {
        status: 200,
        body: {
          title: "Busy",
          current_node: "a-live",
          mapping: {
            "a-live": {
              parent: null,
              message: { id: "a-live", author: { role: "assistant" }, status: "in_progress", content: { content_type: "text", parts: ["..."] } },
            },
          },
        },
      },
    },
    completionBehavior({ onComplete }) {
      started++;
      onComplete({ reason: "done" });
      return { streamRequestId: "r-obs" };
    },
  });

  // Unknown lane_id must return not_found, NEVER past assistant answer
  const badLane = await obsDrv.observeChat({ chat_id: "c-obs", lane_id: "never-existed" });
  assert.equal(badLane.state, "not_found");
  assert.equal(badLane.assistant_text, undefined);

  // Empty chat_id without URL/turn must return unknown, NEVER settled
  const emptyObs = await obsDrv.observeChat({});
  assert.equal(emptyObs.state, "unknown");

  // Unrecognized stream_status must return unknown, NEVER settled
  remoteStatus = "STARTING_UNKNOWN";
  const weirdStatus = await obsDrv.observeChat({ chat_id: "c-obs" });
  assert.equal(weirdStatus.state, "unknown");
  assert.equal(weirdStatus.error, "stream_status_unknown");

  // readChat failure after COMPLETE stream_status must return error, NEVER settled
  remoteStatus = "COMPLETE";
  chatReadStatus = 500;
  const readFail = await obsDrv.observeChat({ chat_id: "c-obs" });
  assert.equal(readFail.state, "unknown");

  // Missing current_node on continuation must fail closed pre-dispatch
  const noHead = await obsDrv.sendMessage({ chat_id: "c-nohead", prompt: "hi" });
  assert.equal(noHead.state, "rejected");
  assert.equal(noHead.executed, false);
  assert.equal(noHead.error, "remote_head_unavailable");
  // Isolate this malformed graph probe from the preceding read-budget test.
  const absentEnv = createMockEnv({apiMap: {
    "GET /backend-api/me": {status: 200, body: {account_id: "acc-1"}},
    "GET /backend-api/conversation/c-absent-node": {status: 200, body: {current_node: "missing-node", mapping: {}}}
  }});
  const absentHead = await absentEnv.driver.sendMessage({
    chat_id: "c-absent-node", expected_account_id: "acc-1",
    native_candidate: { parent_message_id: "missing-node", messages: [{ id: "new-u", role: "user", parts: ["next"] }] }
  });
  assert.equal(absentEnv.startCalls.length, 0);
  assert.equal(absentHead.state, "rejected");
  assert.equal(absentHead.executed, false);
  assert.equal(absentHead.error, "remote_head_unavailable");

  // Remote in_progress head must block continuation send pre-dispatch
  const busyHead = await obsDrv.sendMessage({ chat_id: "c-busy", prompt: "hi" });
  assert.equal(busyHead.state, "rejected");
  assert.equal(busyHead.executed, false);
  assert.equal(busyHead.error, "generation_already_active");
  assert.equal(started, 0);

  // 3. Cold-boot hydration (E1): appServices.httpFetch populated ~120ms after page commit
  const owner = {
    appHost: {},
    appServices: null,
    setAppHost(h) { this.appHost = h; },
    setAppServices(s) { this.appServices = s; },
  };
  setTimeout(() => {
    owner.setAppServices({
      httpFetch: {
        async fetch() {
          return {
            response: {
              status: 200,
              headers: { "content-type": "application/json" },
              body: {
                getReader() {
                  let sent = false;
                  return {
                    async read() {
                      if (sent) return { done: true, value: undefined };
                      sent = true;
                      return { done: false, value: new TextEncoder().encode(JSON.stringify({ items: [{ gizmo: { id: "g-p-cold", display: { name: "ColdProj" } } }] })) };
                    },
                    async cancel() {},
                  };
                },
              },
            },
          };
        },
        cancel() {},
      },
    });
  }, 120);

  const wpReq = (id) => (id === "owner" ? owner : {});
  wpReq.m = {
    owner: function () { return { appHost: 1, appServices: 1, setAppHost: 1, setAppServices: 1 }; },
  };
  const coldSandbox = {
    console,
    Date,
    Math,
    JSON,
    Map,
    Set,
    Array,
    Object,
    String,
    Number,
    Boolean,
    RegExp,
    Error,
    Promise,
    Uint8Array,
    TextEncoder,
    TextDecoder,
    URLSearchParams,
    encodeURIComponent,
    setTimeout,
    clearTimeout,
    location: { origin: "app://-", protocol: "app:", href: "app://-/index.html", pathname: "/" },
    document: { readyState: "complete", body: { innerText: "" }, querySelectorAll: () => [] },
    crypto: { randomUUID: () => "uuid-cold-1" },
    __termuxWebpackRequire: wpReq,
  };
  coldSandbox.window = coldSandbox;
  coldSandbox.globalThis = coldSandbox;
  vm.createContext(coldSandbox);
  vm.runInContext(DRIVER_SRC, coldSandbox);
  const coldProj = await coldSandbox.__termuxChatGptDriver.listProjects({ limit: 10 });
  assert.equal(coldProj.state, "ok");
  assert.equal(coldProj.projects[0].id, "g-p-cold");
});

test("native owner outcome distinguishes terminal done from EOF, abort, missing and future reasons", async () => {
  const nativeMessage = (text, status) => ({
    id: "final-fixture", author: { role: "assistant" }, channel: "final",
    status, end_turn: status === "finished_successfully",
    content: { content_type: "text", parts: [text] }
  });
  for (const [reason, status, expected] of [
    ["done", "finished_successfully", "settled"],
    ["done", "in_progress", "unknown"],
    ["done", "finished_partial_completion", "unknown"],
    ["done", "future_status", "unknown"],
    ["done", undefined, "unknown"],
    ["eof", "finished_successfully", "unknown"],
    ["aborted", "finished_successfully", "unknown"],
    ["future_reason", "finished_successfully", "unknown"],
    [undefined, "finished_successfully", "unknown"],
  ]) {
    let callbacks;

    const {driver,startCalls,streamUpdates} = createMockEnv({
      apiMap: {"GET /backend-api/me": {status:200,body:{account_id:"fixture-account"}}},

      completionBehavior(args) {
        callbacks = args;
        args.onUpdate({type:"message",conversationId:"fixture-chat",message:nativeMessage("ANSWER",status)});
        args.onComplete({reason});
        return {streamRequestId:"fixture-stream"};
      }
    });
    const result = await driver.sendMessage({
      lane_id:"fixture-lane",prompt:"fixture",push_events:true
    });
    assert.equal(result.state,expected,JSON.stringify({reason,status,result}));
    const observed = await driver.observeChat({lane_id:"fixture-lane",chat_id:"fixture-chat",local_only:true});
    assert.deepEqual(JSON.parse(JSON.stringify(observed)),JSON.parse(JSON.stringify(result)));
    assert.equal(observed.account_id,"fixture-account");
    assert.equal(observed.user_message_id,startCalls[0].request.messages[0].id);
    assert.equal(observed.parent_message_id,startCalls[0].request.parent_message_id);
    assert.equal(observed.remote_head,undefined);
    assert.equal(result.assistant_text,expected === "settled" ? "ANSWER" : "");

    assert.equal(streamUpdates.filter(e=>e.kind === "item_upsert" && e.item_kind === "answer" && e.committed).length,expected === "settled" ? 1 : 0);
    if (expected === "unknown") {
      assert.equal((await driver.observeChat({chat_id:"fixture-chat"})).state,"unknown");
      assert.equal((await driver.sendMessage({lane_id:"successor",chat_id:"fixture-chat",prompt:"no replay"})).state,"rejected");
      // Later authoritative observations of the original lane still count.
      callbacks.onUpdate({type:"message",conversationId:"fixture-chat",message:nativeMessage("LATE_COMPLETE","finished_successfully")});
      callbacks.onComplete({reason:"done"});
      const recovered = await driver.observeChat({lane_id:"fixture-lane",chat_id:"fixture-chat"});
      assert.equal(recovered.state,"settled");
      assert.equal(recovered.assistant_text,"LATE_COMPLETE");

    }
    assert.equal(startCalls.length,1);
  }
});

test("inactive conversation cannot settle an exact missing lane or advertise unfinished head as ready", async () => {
  let reads = 0;
  const {driver} = createMockEnv({
    apiMap:{
      "GET /backend-api/me": {status:200,body:{account_id:"fixture"}},
      "GET /backend-api/conversation/fixture-chat/stream_status": {status:200,body:{status:"IDLE"}},
      "GET /backend-api/conversation/fixture-chat": {status:200,body:()=> {
        reads++;
        return {current_node:"u-new",mapping:{
          "a-old":{parent:null,message:{id:"a-old",author:{role:"assistant"},status:"finished_successfully",content:{content_type:"text",parts:["OLD_ANSWER"]}}},
          "u-new":{parent:"a-old",message:{id:"u-new",author:{role:"assistant"},status:"in_progress",content:{content_type:"text",parts:["INTERIM"]}}}
        }};
      }}
    }
  });
  const exact=await driver.observeChat({chat_id:"fixture-chat",lane_id:"missing"});
  assert.equal(exact.state,"not_found");
  assert.equal(exact.assistant_text,undefined);
  assert.equal(reads,0);
  const ready=await driver.observeChat({chat_id:"fixture-chat"});
  assert.equal(ready.state,"unknown");
  assert.equal(ready.assistant_text,undefined);
  assert.equal(reads,1);
});

test("native admission waits for its exact single ACK and rejects missing, cancelled and ignored gates", async () => {
  const apiMap = {"GET /backend-api/me": {status:200,body:{account_id:"fixture"}}};
  for (const mode of ["accept", "cancel", "timeout", "ignore"]) {
    let entered;
    const gate = new Promise(resolve => { entered = resolve; });
    const env = createMockEnv({apiMap, ignoreAdmission:mode === "ignore",
      admissionBehavior(event,ack) { entered({event,ack}); }});
    const pending = env.driver.sendMessage({lane_id:"gate-lane",prompt:"fixture",wait_ms:1000});
    if (mode !== "ignore") {
      const {event,ack} = await gate;
      assert.equal(env.startCalls.length,0);
      assert.equal(env.driver.acknowledgeAdmission("other-lane",event.token),false);
      assert.equal(env.driver.acknowledgeAdmission(event.lane_id,"stale-token"),false);
      if (mode === "accept") {
        assert.equal(ack(),true);
        assert.equal(ack(),false);
      } else if (mode === "cancel") {
        await env.driver.stopGeneration({lane_id:event.lane_id});
        assert.equal(ack(),false);
      }
    }
    const result = await pending;
    assert.equal(result.state,mode === "accept" ? "settled" : mode === "ignore" ? "unknown" : "rejected",mode);
    assert.equal(env.startCalls.length,mode === "accept" || mode === "ignore" ? 1 : 0,mode);
    if (mode === "accept") {
      assert.deepEqual(env.identityUpdates.map(e=>e.kind),["reserved","admission","conversation_identity"]);
      const identity=env.identityUpdates[1].identity;
      assert.equal(identity.user_message_id,env.startCalls[0].request.messages[0].id);
      assert.equal(identity.parent_message_id,env.startCalls[0].request.parent_message_id);
      assert.equal(env.identityUpdates[2].chat_id,result.chat_id);
    } else if (mode === "ignore") {
      assert.equal(result.state,"unknown");
      const replay=await env.driver.sendMessage({lane_id:"gate-lane",prompt:"no replay"});
      assert.equal(replay.error,"original_lane_exists");
    } else {
      assert.equal(result.executed,false);
      if (mode === "timeout") assert.equal(result.error,"dispatch_admission_timeout");
    }
  }
});

test("recoverable native transport events are not terminal; explicit client stop requires terminal evidence", async () => {
  for (const stopped of [false,true]) {
    const {driver,startCalls}=createMockEnv({
      apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"fixture"}}},
      completionBehavior(args) {
        args.onRecoverableError?.({responseStatus:502});
        args.onPrematureTermination?.();
        args.onTransportClose?.();
        args.onUpdate({type:"message",conversationId:"fixture-chat",message:{
          id:"a",author:{role:"assistant"},channel:"final",end_turn:true,
          status:stopped ? "finished_partial_completion" : "finished_successfully",
          metadata:stopped ? {finish_details:{type:"interrupted",reason:"client_stopped"}} : {},
          content:{content_type:"text",parts:["fixture reply"]}
        }});
        args.onComplete({reason:"done"});
        return {streamRequestId:"fixture-stream"};
      }
    });
    assert.equal((await driver.sendMessage({lane_id:"l",prompt:"fixture",wait_ms:1000})).state,stopped ? "stopped" : "settled");
    assert.equal(startCalls.length,1);
  }
});

test("restart graph recovery proves original segment and uses the actual selected continuation head", async () => {
  function makeGraph() {
    const msg=(id,role,text,extra={})=>({id,author:{role},content:{content_type:"text",parts:[text]},...extra});
    return {gizmo_id:"project",conversation_id:"chat",current_node:"hidden",mapping:{
      root:{parent:null,message:null},
      u:{parent:"root",message:msg("u","user","ORIGINAL_USER")},
      c:{parent:"u",message:msg("c","assistant","ORIGINAL_PROGRESS",{channel:"commentary",end_turn:false,status:"finished_successfully"})},
      a:{parent:"c",message:msg("a","assistant","ORIGINAL_ANSWER",{channel:"final",end_turn:true,status:"finished_successfully"})},
      hidden:{parent:"a",message:msg("hidden","tool","HIDDEN_PAYLOAD",{metadata:{is_visually_hidden_from_conversation:true},status:"finished_successfully"})}
    }};
  }
  const origin={lane_id:"original",chat_id:"chat",account_id:"account",project_id:"project",user_message_id:"u",parent_message_id:"root"};
  const priorExecution = ["unfinished_before_anchor","finished_nonterminal_before_anchor","hidden_finished_nonterminal_before_anchor"];
  for (const mode of ["valid","later","wrong_account","wrong_project","wrong_parent","wrong_anchor","node_id_is_not_user_id","cycle","cycle_at_parent","missing_parent","intervening_turn",...priorExecution,"submitted_prelude","partial","earlier_partial","unknown_intermediate","unknown_later","wrong_chat","error","active","stopped","stopped_success_shape","private"]) {
    const graph=makeGraph(); const input={...origin};
    if (mode === "later" || mode === "unknown_later") {
      graph.mapping.u2={parent:"hidden",message:{...graph.mapping.u.message,id:"u2",content:{content_type:"text",parts:["LATER_USER"]}}};
      graph.mapping.a2={parent:"u2",message:{...graph.mapping.a.message,id:"a2",content:{content_type:"text",parts:["LATER_ANSWER"]}}};
      graph.current_node="a2";
      if (mode === "unknown_later") graph.mapping.a2.message.status="future_status";
    }
    if (mode === "wrong_account") input.account_id="other";
    if (mode === "wrong_project") input.project_id="other";
    if (mode === "wrong_parent") input.parent_message_id="other";
    if (mode === "wrong_anchor") input.user_message_id="other";
    if (mode === "node_id_is_not_user_id") graph.mapping.u.message.id="other";
    if (mode === "cycle") graph.mapping.u.parent="hidden";
    if (mode === "cycle_at_parent") graph.mapping.root.parent="u";
    if (mode === "missing_parent") delete graph.mapping.root.parent;
    if (mode === "intervening_turn") {
      graph.mapping.prior={parent:"root",message:{...graph.mapping.a.message,id:"prior",content:{content_type:"text",parts:["OTHER"]}}};
      graph.mapping.u.parent="prior";
    }
    if (priorExecution.includes(mode) || mode === "submitted_prelude") {
      graph.mapping.priorUser={parent:"root",message:{...graph.mapping.u.message,id:"priorUser"}};
      graph.mapping.u.parent="priorUser";
      if (priorExecution.includes(mode)) {
        graph.mapping.priorAssistant={parent:"priorUser",
          message:{...graph.mapping.a.message,id:"priorAssistant",end_turn:false,
            status:mode === "unfinished_before_anchor" ? "in_progress" : "finished_successfully",
            metadata:{is_visually_hidden_from_conversation:mode === "hidden_finished_nonterminal_before_anchor"}}};
        graph.mapping.u.parent="priorAssistant";
      } else {
        graph.mapping.developer={parent:"priorUser",message:{id:"developer",author:{role:"developer"},
          metadata:{is_visually_hidden_from_conversation:true}}};
        graph.mapping.u.parent="developer";
      }
    }
    if (mode === "partial") graph.mapping.a.message.status="finished_partial_completion";
    if (mode === "earlier_partial") graph.mapping.c.message.status="finished_partial_completion";
    if (mode === "unknown_intermediate") graph.mapping.c.message.status="future_status";
    if (mode === "wrong_chat") graph.conversation_id="unrelated-chat";
    if (mode === "error") graph.mapping.a.message.metadata={is_error:true};
    if (["stopped","stopped_success_shape"].includes(mode)) {
      if (mode === "stopped") graph.mapping.a.message.status="finished_partial_completion";
      graph.mapping.a.message.metadata={finish_details:{type:"interrupted",reason:"client_stopped"}};
      graph.current_node="a";
    }
    if (mode === "private") graph.mapping.a.message.channel="analysis";
    let graphReads=0,statusReads=0;
    const env=createMockEnv({apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"account"}},
      "GET /backend-api/conversation/chat/stream_status":{status:200,body:()=>{statusReads++; return {status:mode === "active" ? "IS_STREAMING" : "IDLE"};}},
      "GET /backend-api/conversation/chat":{status:200,body:()=>{graphReads++;return graph;}}
    }});
    const result=await env.driver.observeChat(input);
    const settled=["valid","later","private","unknown_later","submitted_prelude"].includes(mode);
    assert.equal(result.state,settled ? "settled" : ["stopped","stopped_success_shape"].includes(mode) ? "stopped" : "unknown",mode);
    assert.ok(!JSON.stringify(result).includes("HIDDEN_PAYLOAD"),mode);
    assert.ok(!JSON.stringify(result).includes("LATER_ANSWER"),mode);
    if (settled) {
      assert.equal(result.assistant_text,mode === "private" ? "" : "ORIGINAL_ANSWER");
      assert.equal(result.remote_head,["later","unknown_later"].includes(mode) ? null : "hidden");
    }
    if (["valid","later","stopped"].includes(mode)) {
      const resumed=await env.driver.sendMessage({lane_id:"successor",chat_id:"chat",project_id:"project",expected_account_id:"account",wait_ms:1000,
        native_candidate:{parent_message_id:"u",previous_origin:origin,messages:[{id:"new-u",role:"user",parts:["next"]}]}});
      assert.equal(resumed.state,"settled",JSON.stringify(resumed));
      assert.equal(env.startCalls.length,1);
      assert.equal(env.startCalls[0].request.parent_message_id,graph.current_node);
      assert.equal(env.identityUpdates[1].identity.parent_message_id,graph.current_node);
      assert.equal(statusReads,1,"ordinary continuation does not add a stream-status read");
      assert.equal(graphReads,2);
      if (mode === "later") {
        const sync=resumed.items.find(i=>i.id.startsWith("sync:"));
        assert.match(sync.text,/LATER_ANSWER/);
        assert.doesNotMatch(sync.text,/ORIGINAL_ANSWER|HIDDEN_PAYLOAD/);
      }
    } else if (mode === "unknown_later") {
      for (const previous_origin of [origin, undefined]) {
        const refused=await env.driver.sendMessage({lane_id: previous_origin ? "origin-next" : "head-next", chat_id:"chat",
          project_id:"project",expected_account_id:"account",wait_ms:1000,
          native_candidate:{parent_message_id:previous_origin ? "u" : "a",previous_origin,
            messages:[{id:"new-u",role:"user",parts:["next"]}]}});
        assert.equal(refused.state,"rejected");
        assert.equal(refused.error,"native_reconciliation_required");
      }
      assert.equal(env.startCalls.length,0);
    } else {
      assert.equal(env.startCalls.length,0);
    }
  }
});

// The Rust HTTP boundary test also invokes this fixture with the actual
// observeChat parameters received from the production Control router.
test("plain Control cold graph recovery requires the original lane anchor", async () => {
  const lane = "fixture-control-lane";
  const original = "2d801d13-93e9-429a-8923-d8ee9a8295f1";
  const foreign = "11111111-2222-4333-8444-555555555555";
  const makeGraph = (chat, user, answer) => ({
    conversation_id:chat, gizmo_id:null, current_node:"a", mapping:{
      root:{parent:null,message:null},
      [user]:{parent:"root",message:{id:user,author:{role:"user"},
        content:{content_type:"text",parts:["fixture prompt"]}}},
      a:{parent:user,message:{id:"a",author:{role:"assistant"},channel:"final",
        status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:[answer]}}}
    }
  });
  const fixture = async (opts) => {
    let reads=0, graphReads=0, statusReads=0;
    const apiMap={"GET /backend-api/me":{status:200,body:{account_id:"account"}}};
    for (const [chat,user,answer] of [["expected-chat",original,"ORIGINAL_RESULT"],
                                    ["other-chat",foreign,"FOREIGN_RESULT"]]) {
      apiMap["GET /backend-api/conversation/"+chat+"/stream_status"] =
        {status:200,body:()=>{statusReads++;return {status:"IDLE"};}};
      apiMap["GET /backend-api/conversation/"+chat] =
        {status:200,body:()=>{graphReads++;return makeGraph(chat,user,answer);}};
    }
    const env=createMockEnv({apiMap,afterBackendCall:()=>{reads++;}});
    const result=await env.driver.observeChat(opts);
    return {result,reads,graphReads,statusReads,sends:env.startCalls.length};
  };
  // The cross-language test drives a real loopback HTTP request first.
  if (process.env.TERMUX_TEST_CONTROL_OBSERVE_QUERY) {
    const proof=await fixture(JSON.parse(process.env.TERMUX_TEST_CONTROL_OBSERVE_QUERY));
    console.log("CONTROL_GRAPH_RESULT="+JSON.stringify(proof));
    return;
  }
  const origin={lane_id:lane,chat_id:"expected-chat",account_id:"account",project_id:null,
    parent_message_id:"root",user_message_id:original,control_user_message_id:original};
  for (const input of [
    {...origin,chat_id:"other-chat",user_message_id:foreign},
    {...origin,chat_id:"other-chat",user_message_id:foreign,local_only:true}
  ]) {
    const proof=await fixture(input);
    assert.equal(proof.result.state,input.local_only ? "not_found" : "unknown");
    assert.equal(proof.result.assistant_text,undefined);
    assert.equal(proof.reads,0);
    assert.equal(proof.sends,0);
  }
  for (const input of [origin,{...origin,user_message_id:undefined}]) {
    const proof=await fixture(input);
    assert.equal(proof.result.state,"settled");
    assert.equal(proof.result.user_message_id,original);
    assert.equal(proof.result.assistant_text,"ORIGINAL_RESULT");
    assert.equal(proof.statusReads,1);
    assert.equal(proof.graphReads,1);
    assert.equal(proof.sends,0);
  }
  // Internal Core/compaction observations have a separately recorded
  // anchor rather than a Control-derived UUID.
  const internal=await fixture({...origin,chat_id:"other-chat",user_message_id:foreign,
    control_user_message_id:undefined});
  assert.equal(internal.result.assistant_text,"FOREIGN_RESULT");
  assert.equal(internal.sends,0);

  // A tracked Core operation uses its live identity even when accessed
  // through Control (for example an attached Orch participant).
  const live=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account"}}}});
  const sent=await live.driver.sendMessage({lane_id:lane,wait_ms:1000,
    native_candidate:{parent_message_id:"root",messages:[{id:foreign,role:"user",parts:["Core"]}]}});
  assert.equal(sent.state,"settled");
  assert.equal(sent.user_message_id,foreign);
  const local=await live.driver.observeChat({lane_id:lane,user_message_id:foreign,
    control_user_message_id:original,local_only:true});
  assert.equal(local.state,"settled");
  assert.equal(local.user_message_id,foreign);
  const conflicting=await live.driver.observeChat({lane_id:lane,user_message_id:original,
    control_user_message_id:original,local_only:true});
  assert.equal(conflicting.state,"unknown");
  assert.equal(live.startCalls.length,1);
});

test("native callback pairs preserve independent updates and all original terminal evidence", async () => {
  const account={"GET /backend-api/me":{status:200,body:{account_id:"account"}}};
  const message=(id,status="finished_successfully",extra={})=>({id,author:{role:"assistant"},channel:"final",
    status,end_turn:status==="finished_successfully",content:{content_type:"text",parts:["ANSWER_"+id]},...extra});
  for (const mode of ["usage_only","earlier_active","stopped_then_bookkeeping","active_then_stopped","completed_then_stopped","visible_after_stopped","repeated_stopped_after_visible","empty_done","empty_finished"]) {
    const env=createMockEnv({apiMap:account,completionBehavior(a){
      const update=(msg)=>({type:"message",conversationId:"chat",message:msg});
      const paired=(msg)=>{
        const u=update(msg);
        a.onDecodedEvent({update:u});
        a.onUpdate(u);
      };
      a.onEarlyStreamHandoff("chat");
      if (mode==="usage_only") {
        a.onDecodedEvent({payload:{usage:{input_tokens:1,output_tokens:1}}});
        a.onUpdate(update(message("partial","in_progress")));
      } else if (mode==="earlier_active") {
        paired(message("active","in_progress",{channel:"commentary",end_turn:false}));
        paired(message("complete"));
      } else if (["stopped_then_bookkeeping","active_then_stopped","completed_then_stopped","visible_after_stopped","repeated_stopped_after_visible"].includes(mode)) {
        if(mode==="active_then_stopped") paired(message("active","in_progress",{end_turn:false}));
        if(mode==="completed_then_stopped") paired(message("completed"));
        paired(message("stopped","finished_partial_completion",{end_turn:true,metadata:{finish_details:{type:"interrupted",reason:"client_stopped"}}}));
        if(mode==="stopped_then_bookkeeping") paired(message("bookkeeping","finished_successfully",{channel:"commentary",end_turn:false,metadata:{is_visually_hidden_from_conversation:true}}));
        if(["visible_after_stopped","repeated_stopped_after_visible"].includes(mode)) paired(message("visible","finished_successfully",{channel:"commentary",end_turn:false}));
        if(mode==="repeated_stopped_after_visible") paired(message("stopped","finished_partial_completion",{end_turn:true,metadata:{finish_details:{type:"interrupted",reason:"client_stopped"}}}));
      } else if (mode==="empty_finished") {
        paired(message("empty","finished_successfully",{content:{content_type:"text",parts:[""]}}));
      }
      a.onComplete({reason:"done"});
      return {streamRequestId:"stream"};
    }});
    const r=await env.driver.sendMessage({lane_id:mode,prompt:"probe",push_events:true});
    assert.equal(r.state,mode==="stopped_then_bookkeeping"?"stopped":mode==="empty_finished"?"settled":"unknown",mode);
    if (mode==="empty_finished") assert.equal(r.output_unavailable,true);
    assert.equal(env.startCalls.length,1);
  }
});

test("late original chat identity both consumes scoped stop and survives unsuccessful reconciliation", async () => {
  const account={"GET /backend-api/me":{status:200,body:{account_id:"account"}},
    "GET /backend-api/conversation/chat/stream_status":{status:503,body:{error:"unavailable"}}};
  for (const order of ["handle_first","chat_first","error_before_chat"]) {
    let callbacks,releaseHandle,started;
    const ready=new Promise(r=>{started=r;});
    const handle=new Promise(r=>{releaseHandle=r;});
    const env=createMockEnv({apiMap:account,async completionBehavior(a){
      callbacks=a;started();
      if(order==="chat_first") await handle;
      return {streamRequestId:"stream"};
    }});
    const sending=env.driver.sendMessage({lane_id:"late",prompt:"probe",wait_ms:0});
    await ready;
    if(order!=="chat_first") await sending;
    const stopped=await env.driver.stopGeneration({lane_id:"late"});
    assert.equal(stopped.state,"in_progress");
    assert.equal(env.stopCalls.length,0);
    if(order==="error_before_chat") callbacks.onError({responseStatus:503,message:"transport interrupted"});
    callbacks.onEarlyStreamHandoff("chat");
    releaseHandle();
    await sending;
    await new Promise(r=>setTimeout(r,5));
    assert.equal(env.stopCalls.length,1,order);
    assert.equal(env.stopCalls[0].body.conversation_id,"chat");
    callbacks.onError({responseStatus:503,message:"transport interrupted"});
    const obs=await env.driver.observeChat({lane_id:"late",chat_id:"chat"});
    assert.equal(obs.state,"unknown");
    assert.equal(obs.chat_id,"chat");
    assert.equal(obs.account_id,"account");
    assert.equal(obs.user_message_id,env.startCalls[0].request.messages[0].id);
    assert.equal(obs.parent_message_id,env.startCalls[0].request.parent_message_id);
  }
});

test("a proved authoritative head cannot be replaced by an original-user sibling", async () => {
  const msg=(id,role,status)=>({id,author:{role},status,end_turn:role==="assistant",
    channel:role==="assistant"?"final":undefined,content:{content_type:"text",parts:[id]}});
  const graph={conversation_id:"chat",gizmo_id:"project",current_node:"b",mapping:{
    root:{id:"root",parent:null,message:null},
    u:{id:"u",parent:"root",message:msg("u","user","finished_successfully")},
    a:{id:"a",parent:"u",message:msg("a","assistant","finished_successfully")},
    b:{id:"b",parent:"u",message:msg("b","assistant","finished_successfully")}
  }};
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account"}},
    "GET /backend-api/conversation/chat":{status:200,body:graph}}});
  const r=await env.driver.sendMessage({lane_id:"next",chat_id:"chat",project_id:"project",expected_account_id:"account",
    native_candidate:{parent_message_id:"a",previous_origin:{user_message_id:"u",parent_message_id:"root"},
      messages:[{id:"new-user",role:"user",parts:["next"]}]}});
  assert.equal(r.state,"rejected");
  assert.equal(r.error,"stale_conversation_branch");
  assert.equal(env.startCalls.length,0);
});

test("native startup signal rejection before the admission hook is nonexecution", async () => {
  let ready;
  const started=new Promise(r=>{ready=r;});
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account"}}},
    startupBehavior: async a=>{
      ready();
      if (!a.startupSignal.aborted) await new Promise(r=>a.startupSignal.addEventListener("abort",r,{once:true}));
      a.startupSignal.throwIfAborted();
    }});
  const sending=env.driver.sendMessage({lane_id:"startup",prompt:"probe",wait_ms:0});
  await started;
  await env.driver.stopGeneration({lane_id:"startup"});
  const r=await sending;
  assert.equal(r.state,"rejected");
  assert.equal(r.executed,false);
  assert.equal(env.startCalls.length,0);
});

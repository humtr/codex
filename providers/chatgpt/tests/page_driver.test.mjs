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

function createMockEnv({ url = "https://chatgpt.com/c/conv-12345678", apiMap = {}, completionBehavior, stopBehavior, localFunctionSubmit, now = Date.now, monotonic = now, afterBackendCall = () => {}, afterPublicEvent = () => {}, admissionBehavior, startupBehavior, ignoreAdmission = false, deferredAdmission = false, preserveOmission = false, electron = false, nativeIdentity, nativeGuard, timers } = {}) {
  const startCalls = [];
  const cancelCalls = [];
  const stopCalls = [];
  const streamUpdates = [];
  const identityUpdates = [];
  const guardRejects = [];
  const nativeAttempts = [];
  const accountAtom = {};
  const userAtom = {};
  const scope = {
    node: {}, set() {},
    get(atom) {
      const identity = nativeIdentity?.();
      if (atom === accountAtom) return identity?.id;
      if (atom === userAtom) return identity?.userId;
      return mockCompletionClient;
    },
  };

  const mockCompletionClient = {
    scope,
    async startCompletionStream(args) {
      nativeAttempts.push(args.expectedAccountId);
      if (startupBehavior) await startupBehavior(args);
      if (deferredAdmission) {
        // Native start can return a handle while its asynchronous transport
        // is still preparing the first-dispatch gate.
        setTimeout(async () => {
          try {
            await args.beforeFirstDispatch();
            args.startupSignal.throwIfAborted();
            startCalls.push(args);
            args.onUpdate({type:"message",conversationId:"deferred-chat",message:{
              id:"deferred-answer",author:{role:"assistant"},recipient:"all",
              channel:"final",status:"finished_successfully",end_turn:true,
              content:{content_type:"text",parts:["admitted"]}
            }});
            args.onComplete({reason:"done"});
          } catch (err) { args.onError(err); }
        },20);
        return {streamRequestId:"deferred-stream"};
      }
      if (!ignoreAdmission) await args.beforeFirstDispatch();
      args.startupSignal.throwIfAborted();
      if (nativeGuard && args.expectedAccountId !== nativeGuard()) {
        guardRejects.push({path:"native_completion",pin:args.expectedAccountId});
        throw Object.assign(Error("native account changed before request"), {responseStatus:409,errorCode:"account_changed"});
      }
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
    location: new URL(electron ? "app://-/index.html" : url),
    window: { location: new URL(electron ? "app://-/index.html" : url) },
    document: {
      querySelector: () => null,
      querySelectorAll: () => [],
      getElementById: () => electron ? {__reactFiberFixture:{memoizedProps:{value:scope}}} : null,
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
        afterPublicEvent(event);
      }
    },
    fetch: async (reqUrl, opts = {}) => {
      afterBackendCall(reqUrl, opts);
      const key = `${(opts.method || "GET").toUpperCase()} ${reqUrl}`;
      const hit = apiMap[key] || apiMap[reqUrl];
      if (!hit) {
        return { ok: false, status: 404, text: async () => JSON.stringify({ error: "not_found" }) };
      }
      if (hit.wait) await hit.wait;
      const status = typeof hit.status === "function" ? hit.status(opts) : hit.status;
      const body = typeof hit.body === "function" ? hit.body(opts) : hit.body;
      return {
        ok: status >= 200 && status < 300,
        status,
        headers: (typeof hit.headers === "function" ? hit.headers(opts) : hit.headers) || {},
        text: async () => {
          if (hit.bodyWait) await hit.bodyWait;
          return typeof body === "string" ? body : JSON.stringify(body);
        },
      };
    },
    setTimeout: timers?.setTimeout ?? ((fn, ms) => setTimeout(fn, ms >= 30000 ? ms : Math.min(ms || 0, 50))),
    clearTimeout: timers?.clearTimeout ?? clearTimeout,
    AbortController, performance: {now:monotonic},
    Intl,
    URL,
    Date: class extends Date { static now() { return now(); } },
    TextEncoder, TextDecoder, Uint8Array, Headers,
  };
  if (electron) {
    const httpFetch = {
      async fetch(_id, init) {
        const pin=init.headers?.["X-OpenAI-Expected-Account-Id"];
        if (pin != null && nativeGuard && pin !== nativeGuard()) {
          guardRejects.push({path:init.url,pin});
          return {responseType:"error",responseStatus:409,errorCode:"account_changed"};
        }
        const response=await sandbox.fetch("/backend-api"+init.url,init);
        let sent=false;
        return {response:{status:response.status,headers:new Headers(response.headers || {}),
          body:{getReader(){return {
            async read(){
              if(sent)return {done:true};
              sent=true;
              return {done:false,value:new TextEncoder().encode(await response.text())};
            },
            async cancel(){},releaseLock(){}
          };}}}};
      },
      async cancel(){},
    };
    const owner={appHost:{},appServices:{httpFetch},setAppHost(){},setAppServices(){}};
    const auth={chatGptAuthenticatedAccountId$:accountAtom,chatGptAuthenticatedUserId$:userAtom};
    const wpReq=id=>id==="owner"?owner:auth;
    wpReq.m={owner:function(){return {appHost:1,appServices:1,setAppHost:1,setAppServices:1};}};
    if (nativeIdentity) wpReq.m.auth=function(){return {chatGptAuthenticatedAccountId$:()=>null,chatGptAuthenticatedUserId$:()=>null};};
    sandbox.__termuxWebpackRequire=wpReq;
  }
  sandbox.globalThis = sandbox;
  vm.runInNewContext(DRIVER_SRC, sandbox);
  const driver = sandbox.__termuxChatGptDriver;
  for (const method of ["listProjects", "readProject", "createProject"]) {
    const project = driver[method];
    driver[method] = (opts, expiresAt = now() + 30_000) => project(opts, expiresAt);
  }
  const send = driver.sendMessage;
  let gate = 0;
  driver.sendMessage = (opts = {}) => send({ ...(preserveOmission ? {} : {model:"auto"}), ...opts, admission_token: `fixture-gate-${++gate}` });
  return { driver, startCalls, cancelCalls, stopCalls, streamUpdates, identityUpdates, guardRejects, nativeAttempts };
}

test("account-only status uses the same verified pin as native dispatch when /me omits it", async () => {
  const reads=[];
  const { driver, guardRejects }=createMockEnv({electron:true,nativeGuard:()=>"verified-account",apiMap:{
    "GET /backend-api/me":{status:200,body:options=>{
      const scope=options.headers?.["X-OpenAI-Expected-Account-Id"];
      reads.push(scope || "unscoped");
      return {id:"fixture-user"};
    }},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{
      accounts:{"other-account":{account:{}}, "verified-account":{account:{}}}
    }}
  }});
  const status=await driver.status({account_only:true});
  assert.equal(status.auth_state,"authenticated");
  assert.equal(status.account.id,"fixture-user");
  assert.equal(status.account.account_id,"verified-account");
  assert.deepEqual(reads,["unscoped","verified-account"]);
  assert.deepEqual(guardRejects,[{path:"/me",pin:"other-account"}]);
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
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false": {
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
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50": {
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
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false": {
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
  let now = Date.now();

  const routes = {
    "GET /me": {
      status: 200,
      body: { id: "u-electron", name: "Desktop User", orgs: { data: [{ id: "acc-e1", title: "Plus", is_personal: true }] } },
    },
    "GET /models?iim=false&include_icons=false&is_gizmo=false": {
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
    Date: class extends Date { static now() { return now; } },
    AbortController, performance: {now:() => now},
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

  const beforeCooldown = seenRequests.length;
  assert.equal((await driver.status()).retry_after,"37");
  assert.equal(seenRequests.length,beforeCooldown,"status must not bypass shared Retry-After");
  now += 37001;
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
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50&cursor=page2": {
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
      "GET /backend-api/me":{status:200,body:{account_id:"ws-3ebe5ee5"}},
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
        status: 200, body: { gizmo_id: "g-p-other", current_node: "node",
          mapping: { node: { parent: null, message: { author: { role: "assistant" }, status: "finished_successfully" } } } },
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

test("membership resolves an absent native account, never substitutes a display user pin", async () => {
  let active = "workspace", hasAtom = false;
  const accounts = {personal:{account:{}}, workspace:{account:{}}};
  const env = createMockEnv({electron:true,nativeGuard:()=>active,nativeIdentity:()=>hasAtom?{id:active,userId:"user-pinned"}:null,apiMap:{
    "GET /backend-api/me":{status:200,body:opts=>{
      const expected = opts.headers?.["X-OpenAI-Expected-Account-Id"];
      assert.ok(!expected || expected === active);
      return {id:"user-pinned"};
    }},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{accounts}},
  }});
  const params = {project_id:"g-p-pinned",prompt:"Resume",wait_ms:1000};
  const first = await env.driver.sendMessage(params);
  assert.equal(first.state,"settled");
  assert.equal(first.account_id,"workspace");
  hasAtom = true;
  assert.equal((await env.driver.sendMessage({...params,expected_account_id:"user-pinned"})).error,"pinned_account_mismatch");
  active = "personal";
  assert.equal((await env.driver.sendMessage({...params,expected_account_id:"workspace"})).error,"pinned_account_mismatch");
  assert.equal(env.startCalls.length,1);
});

test("scoped membership probes are sequential and stop on the second positive match", async () => {
  let guardIndex=0, inFlight=0, peak=0;
  const guardAccounts=["a","b","c"];
  const scopedRequests=[], releases=[], arrivalWaiters=[];
  const waitForScopedRequest=()=>new Promise(resolve=>arrivalWaiters.push(resolve));
  const env=createMockEnv({electron:true,nativeGuard:()=>guardAccounts[guardIndex++] ?? null,nativeIdentity:()=>null,
    afterBackendCall:(url,options)=>{
      if(url!=="/backend-api/me") return;
      const scope=options.headers?.["X-OpenAI-Expected-Account-Id"];
      if(!scope) return;
      scopedRequests.push(scope);
      inFlight++;
      peak=Math.max(peak,inFlight);
      arrivalWaiters.shift()?.();
      return new Promise(resolve=>releases.push(()=>{inFlight--;resolve();}));
    },apiMap:{
    "GET /backend-api/me":{status:200,body:{id:"user-pinned"}},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{accounts:{
      a:{account:{}},b:{account:{}},c:{account:{}},
    }}},
  }});
  const first=waitForScopedRequest();
  const resultPromise=env.driver.sendMessage({project_id:"g-p-pinned",prompt:"fixture",wait_ms:1000});
  await first;
  assert.deepEqual(scopedRequests,["a"]);
  assert.equal(inFlight,1);

  const second=waitForScopedRequest();
  releases.shift()();
  await second;
  assert.deepEqual(scopedRequests,["a","b"]);
  assert.equal(inFlight,1);

  releases.shift()();
  const result=await resultPromise;
  assert.equal(peak,1);
  assert.equal(result.error,"pinned_account_unavailable");
  assert.equal(result.executed,false);
  assert.deepEqual(scopedRequests,["a","b"],"the third membership candidate must not be probed");
  assert.equal(env.startCalls.length,0);
});

test("scoped membership stops on its first backend 429 and preserves Retry-After", async () => {
  const requestLog=[];
  let apiMap;
  apiMap={
    "GET /backend-api/me":{status:200,body:options=>{
      if(!options.headers?.["X-OpenAI-Expected-Account-Id"]) {
        apiMap["GET /backend-api/me"]={status:429,headers:{"retry-after":"17"},body:{error:"limited"}};
        return {id:"user-pinned"};
      }
      return {id:"user-pinned"};
    }},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{accounts:{
      a:{account:{}},b:{account:{}},c:{account:{}},
    }}},
  };
  const env=createMockEnv({electron:true,nativeGuard:()=>"a",nativeIdentity:()=>null,
    afterBackendCall:(url,options)=>{
      if(url==="/backend-api/me") requestLog.push(options.headers?.["X-OpenAI-Expected-Account-Id"] || "unscoped");
    },apiMap});
  const result=await env.driver.sendMessage({prompt:"fixture",wait_ms:1000});
  assert.equal(result.error,"backend_http_429");
  assert.equal(result.retry_after,"17");
  assert.deepEqual(requestLog,["unscoped","a"]);
  assert.deepEqual(env.guardRejects,[]);
  assert.equal(env.startCalls.length,0);
});

test("scoped membership shares read admission after earlier reads spend tokens", async () => {
  const requestLog=[], paths=[];
  const apiMap={
    "GET /backend-api/me":{status:200,body:options=>{
      const scope=options.headers?.["X-OpenAI-Expected-Account-Id"];
      requestLog.push(scope || "unscoped");
      return {id:"user-pinned"};
    }},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{accounts:{personal:{account:{}},workspace:{account:{}}}}},
  };
  for(let i=0;i<4;i++) {
    apiMap[`GET /backend-api/conversation/budget-spend-${i}`]={status:200,body:stage2Graph()};
  }
  const env=createMockEnv({electron:true,nativeGuard:()=>"workspace",nativeIdentity:()=>null,
    afterBackendCall:url=>paths.push(url),apiMap});
  for(let i=0;i<4;i++) {
    const read=await env.driver.readChat({chat_id:`budget-spend-${i}`,expected_account_id:"workspace"});
    assert.equal(read.state,"ok");
  }
  const result=await env.driver.sendMessage({project_id:"g-p-pinned",prompt:"fixture",wait_ms:1000});
  assert.equal(result.error,"local_rate_limit");
  assert.equal(typeof result.retry_after,"string",JSON.stringify(result));
  assert.deepEqual(requestLog,["unscoped"],"the scoped /me must be rejected before HTTP after pre-spending the read budget");
  assert.deepEqual(paths,[
    "/backend-api/conversation/budget-spend-0",
    "/backend-api/conversation/budget-spend-1",
    "/backend-api/conversation/budget-spend-2",
    "/backend-api/conversation/budget-spend-3",
    "/backend-api/me",
    "/backend-api/accounts/check/v4-2023-04-27",
  ]);
  assert.equal(env.startCalls.length,0);
  const limitedRead=await env.driver.readChat({chat_id:"budget-limited",expected_account_id:"workspace"});
  assert.equal(limitedRead.error,"local_rate_limit");
  assert.equal(limitedRead.retry_after,result.retry_after,"the scoped failure must preserve the exact limiter retry_after");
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

  // 1. Input messages never leak; structured thoughts, raw_cot, hidden, hide_all recap, and bare analysis stay excluded.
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
  decoded(message("pre-2", { content_type: "text", parts: ["Step 1 preamble"] },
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
  assert.ok(!itemEvents.some((event) => event[1] === "analysis:analysis"));
  assert.ok(!itemEvents.some((event) => event[1] === "thought:direct-parts"));
  assert.ok(!streamUpdates.some((event) => event.kind === "item_upsert" &&
    event.item_kind === "reasoning_summary" && event.item_id === "analysis:analysis"));
  // Before onComplete: only public progress and revisable answer snapshots.
  assert.deepEqual(itemEvents, [
    ["lane", "thought:think:1", "reasoning_summary", "**Step 1 heading**\nPRIVATE_THOUGHT_BODY", true],
    ["lane", "thought:think:2", "reasoning_summary", "**Checking files**\nPRIVATE_THOUGHT_BODY", true],
    ["lane", "thought:think:3", "reasoning_summary", "**Reviewing changes**\nLine A\nLine B", true],
    ["lane", "title:titled:0", "reasoning_summary", "Reading metadata title", true],
    ["lane", "recap:recap", "reasoning_summary", "Visible recap", true],
    ["lane", "commentary:pre-1", "commentary", "Step 1 preamble", true],
    ["lane", "commentary:pre-2", "commentary", "Step 1 preamble", true],
    ["lane", "answer:ans-1", "answer", "Draft A", false],
    ["lane", "answer:ans-1", "answer", "Replaced 한국어  text", false],
    ["lane", "answer:ans-1", "answer", "  Final 한국어 🚀 answer\nLine 2", true],
  ]);

  callbacks.onComplete({ reason: "done" });
  const settled = await result;
  assert.equal(settled.state, "settled");
  assert.equal(settled.account_id, "acc-1");
  assert.ok(!JSON.stringify(settled).includes("ECHO"));
  assert.ok(!JSON.stringify(settled).includes("DUPLICATE_ON_UPDATE"));
  assert.ok(!settled.items.some((item) => item.id === "analysis:analysis"));
  assert.ok(!settled.items.some((item) => item.id === "thought:direct-parts"));
  assert.equal(settled.assistant_text, "  Final 한국어 🚀 answer\nLine 2");
  assert.deepEqual(
    JSON.parse(JSON.stringify(settled.items)).map((x) => [x.kind, x.text]),
    [
      ["reasoning_summary", "**Step 1 heading**\nPRIVATE_THOUGHT_BODY"],
      ["reasoning_summary", "**Checking files**\nPRIVATE_THOUGHT_BODY"],
      ["reasoning_summary", "**Reviewing changes**\nLine A\nLine B"],
      ["reasoning_summary", "Reading metadata title"],
      ["reasoning_summary", "Visible recap"],
      ["commentary", "Step 1 preamble"],
      ["commentary", "Step 1 preamble"],
      ["answer", "  Final 한국어 🚀 answer\nLine 2"],
    ]
  );

  // Non-streaming projection keeps each MCP call by source ID and ignores an identical same-ID revision.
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
      message: { id: "mcp2", author: { role: "assistant" }, recipient: "TermuxShell.termux_shell", content: { text: "{\"command\":\"ls\"}" }, status: "finished_successfully" },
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
    { id: "mcp:mcp2", kind: "reasoning_summary", text: "Running TermuxShell.termux_shell" },
    { id: "answer:a1", kind: "answer", text: "Final NS" },
  ]);
  assert.equal(nonStreamEnv.streamUpdates.length, 0);
});

test("MCP progress distinguishes successful, failed, and unfinished results", async () => {
  let callbacks;
  let ready;
  const started = new Promise((resolve) => { ready = resolve; });
  const { driver, streamUpdates } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior(args) { callbacks = args; ready(); return { streamRequestId: "stream-mcp-status" }; },
  });
  const result = driver.sendMessage({ lane_id: "lane-mcp-status", prompt: "test", push_events: true, wait_ms: 5000 });
  await started;
  const update = (message) => callbacks.onUpdate({
    type: "message", conversationId: "conv-mcp-status", message,
  });
  update({ id: "mcp-request", author: { role: "assistant" }, recipient: "TermuxShell.termux_shell",
    status: "finished_successfully", content: { content_type: "code", text: "SECRET_ARGUMENT" } });
  update({ id: "mcp-complete", author: { role: "tool", name: "TermuxShell.termux_shell" },
    status: "finished_successfully", metadata: { tool_response_metadata: { mcp_tool_result: { isError: false } } },
    content: { content_type: "text", parts: ["SECRET_SUCCESS_OUTPUT"] } });
  update({ id: "mcp-in-progress", author: { role: "tool", name: "TermuxShell.termux_shell" },
    status: "in_progress", metadata: { tool_response_metadata: { mcp_tool_result: { isError: false } } },
    content: { content_type: "text", parts: ["SECRET_UNFINISHED_OUTPUT"] } });
  update({ id: "mcp-missing-status", author: { role: "tool", name: "TermuxShell.termux_shell" },
    metadata: { tool_response_metadata: { call_tool_result: { isError: false } } },
    content: { content_type: "text", parts: ["SECRET_UNQUALIFIED_OUTPUT"] } });
  update({ id: "mcp-failed-message", author: { role: "tool", name: "TermuxShell.termux_shell" },
    status: "finished_successfully", is_error: true,
    metadata: { tool_response_metadata: { call_tool_result: { isError: false } } } });
  update({ id: "mcp-failed-result", author: { role: "tool", name: "TermuxShell.termux_shell" },
    status: "finished_successfully", metadata: { tool_response_metadata: { mcp_tool_result: { isError: true } } } });
  update({ id: "mcp-failed-call-result", author: { role: "tool", name: "TermuxShell.termux_shell" },
    status: "finished_successfully", metadata: { tool_response_metadata: { call_tool_result: { isError: true } } } });
  callbacks.onComplete({ reason: "done" });

  const settled = await result;
  assert.equal(settled.state, "settled");
  assert.equal(settled.assistant_text, "");
  assert.equal(settled.output_unavailable, true);
  const expected = [
    ["mcp:mcp-request", "Running TermuxShell.termux_shell"],
    ["mcp:mcp-complete", "Completed TermuxShell.termux_shell"],
    ["mcp:mcp-failed-message", "Failed TermuxShell.termux_shell"],
    ["mcp:mcp-failed-result", "Failed TermuxShell.termux_shell"],
    ["mcp:mcp-failed-call-result", "Failed TermuxShell.termux_shell"],
  ];
  assert.deepEqual(streamUpdates.filter((event) => event.kind === "item_upsert" && event.item_kind === "reasoning_summary")
    .map((event) => [event.item_id, event.text]), expected);
  assert.ok(streamUpdates.filter((event) => event.kind === "item_upsert" && event.item_kind === "reasoning_summary")
    .every((event) => event.committed));
  assert.ok(!JSON.stringify(streamUpdates).includes("SECRET_"));
  assert.ok(!streamUpdates.some((event) => event.item_id === "mcp:mcp-in-progress" || event.item_id === "mcp:mcp-missing-status"));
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
              id: args.request.conversation_id ? "ans-mcp-2" : "ans-mcp-1",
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

  // Follow-up verifies the same account once and continues from remote_head.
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
  assert.equal(second.message_id, "ans-mcp-2");
  assert.notEqual(second.message_id, first.message_id);
  assert.deepEqual(apiHits, ["GET /me", "GET /me"]);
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
      electron:true, nativeGuard:verifiedAccounts.length === 2 ? undefined : () => verifiedAccounts[0] || "unlisted",
      apiMap: {
        "GET /backend-api/me": {
          status: 200,
          body: (opts) => {
            const expected = opts.headers?.["X-OpenAI-Expected-Account-Id"];
            assert.ok(!expected || verifiedAccounts.includes(expected));
            return { id: "authenticated-user" };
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
  assert.deepEqual(live.filter((e) => e.item_kind === "reasoning_summary").map((e) => e.text), []);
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
  const { driver, streamUpdates } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } } },
    completionBehavior({ onDecodedEvent, onComplete }) {
      const emit = (msg) => onDecodedEvent({
        update: { type: "message", conversationId: "ext-chat", message: msg },
      });
      const positiveExtension = driver.__testScenario === "positive-extension";
      const emitCommentary = () => emit({
        id: "commentary-1",
        author: { role: "assistant" },
        channel: "commentary",
        status: "finished_successfully",
        end_turn: false,
        content: { content_type: "text", parts: ["Checking details..."] },
      });
      if (positiveExtension) emitCommentary();
      emit({
        id: "msg-1",
        author: { role: "assistant" },
        channel: "final",
        status: "in_progress",
        content: { content_type: "text", parts: ["Part 1."] },
      });
      if (!positiveExtension) emitCommentary();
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
  assert.equal(settled.assistant_text, "Part 1.\nPart 2 grows completely.");
  const ordered = streamUpdates.filter(e => e.lane_id === "ext-lane" && e.kind === "item_upsert");
  assert.deepEqual(ordered.map(e => [e.item_id,e.committed]), [
    ["answer:msg-1",false],["commentary:commentary-1",true],
    ["answer:msg-1",false],["answer:msg-1",false],["answer:msg-1",false],["answer:msg-1",true],
  ]);
  assert.equal(settled.items.filter(i=>i.kind==="answer").length,1);

  driver.__testScenario = "positive-extension";
  const positive = await driver.sendMessage({ lane_id: "ext-lane-positive", prompt: "go", push_events: true });
  assert.equal(positive.state, "settled");
  const liveUpdates = streamUpdates.filter((e) => e.lane_id === "ext-lane-positive" && e.item_id === "answer:msg-1" && e.kind === "item_upsert");
  assert.ok(liveUpdates.length >= 3, `expected live extending answer snapshots, got ${liveUpdates.length}`);
  assert.equal(liveUpdates[0].text, "Part 1.");
  assert.equal(liveUpdates.at(-1).text, "Part 1.\nPart 2 grows completely.");
  const visible = positive.items.filter((i) => i.kind === "answer" || i.kind === "commentary");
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
  const page = "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  const {driver} = createMockEnv({
    electron:true,nativeGuard:()=>"fixture",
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
  const next = driver.listProjects({limit:100,cursor:p1.next_cursor,expected_account_id:p1.account_id});
  setTimeout(() => { time += 2000; }, 10);
  const p2 = await next;
  assert.equal(p2.state, "ok");
  assert.equal(p2.projects[0].name, "codex");
  assert.equal(p2.next_cursor, null);
  assert.equal(reads, 8);
  time += 2000;
  assert.equal((await driver.listProjects({limit:100,cursor:"bad",expected_account_id:p1.account_id})).error,"project_list_invalid");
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

test("project conversation read uses one direct read and membership is fresh", async () => {
  let time = 100_000;
  let checks = 0;
  let projects = 0;
  const {driver} = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me":{status:200,body:{account_id:"fixture"}},
      "GET /backend-api/gizmos/g-p-fixture/conversations?limit=20": { status: 200, body: () => {
        projects++;
        return { items: [{id:"fixture-chat",title:"Fixture"}], cursor:null };
      }},
      "GET /backend-api/accounts/check/v4-2023-04-27": { status: 200, body: () => {
        checks++;
        return {accounts: {fixture: {account: {account_id: "fixture"}}}, account_ordering: ["fixture"]};
      }},
    },
  });
  const project = await driver.readProject({ project_id: "g-p-fixture", limit:20 });
  assert.equal(project.state, "ok");
  assert.equal(project.project_id,"g-p-fixture");
  assert.equal(project.chats.length,1);
  assert.equal(project.chats[0].id,"fixture-chat");
  assert.equal(projects, 1);
  await driver.listConnectors({ include_details: false });
  time += 10000;
  await driver.listConnectors({ include_details: false });
  assert.equal(checks, 2);
  time += 20000;
  await driver.listConnectors({ include_details: false });
  assert.equal(checks, 3);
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

  // One refill opportunity is reserved; competing distinct reads fail fast.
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
  assert.equal(st2.rate_limiter.read.waited, 2, "one new pacing waiter reserves the refill");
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
  assert.equal(stopCalls.length, 2, "explicit retry while still in progress");
  allowStop = true;
  assert.equal((await stop()).state, "in_progress");
  assert.equal(stopCalls.length, 3, "explicit retry after an uncertain return");
  assert.equal((await stop()).state, "in_progress");
  assert.equal(stopCalls.length, 3, "ACK is not retried");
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

test("explicit original-lane recovery resolves a lost callback without dispatch or a stop receipt", { timeout: 5000 }, async () => {
  for (const mode of ["normal", "stopped", "pending-handle", "pending-stop", "callback-wins", "eof-graph", "eof-callback"]) {
    const lane = "stalled-original", chat = "stall-chat", account = "fixture";
    const path = `/backend-api/conversation/${chat}`;
    const reads = [];
    let now = Date.now(), callbacks, graph, remoteStatus = "IS_STREAMING";
    let entered, offerHandle, stopEntered, acknowledgeStop;
    const started = new Promise(resolve => { entered = resolve; });
    const handle = new Promise(resolve => { offerHandle = resolve; });
    const stopping = new Promise(resolve => { stopEntered = resolve; });
    const stopAck = new Promise(resolve => { acknowledgeStop = resolve; });
    const final = deliveryMessage("graph-answer", {
      status: mode === "stopped" ? "finished_partial_completion" : "finished_successfully",
      end_turn: true,
      metadata: mode === "stopped" ? { finish_details: { type: "interrupted", reason: "client_stopped" } } : {},
      content: { content_type: "text", parts: ["ORIGINAL_FIXTURE_RESULT"] },
    });
    const env = createMockEnv({
      electron: true, nativeIdentity: () => ({ id: account }), now: () => now,
      apiMap: {
        [`GET ${path}/stream_status`]: { status: 200, body: () => ({ status: remoteStatus }) },
        [`GET ${path}`]: { status: 200, body: () => graph },
      },
      afterBackendCall(url, options) {
        if (!url.startsWith(path)) return;
        assert.equal(options.headers["X-OpenAI-Expected-Account-Id"], account);
        reads.push(url);
        if (url === path && mode === "callback-wins" && graph?.current_node === final.id) {
          callbacks.onUpdate({ type: "message", conversationId: chat,
            message: { ...final, id: "callback-answer" } });
          callbacks.onComplete({ reason: "done" });
        }
      },
      completionBehavior(args) {
        if (args.request.messages[0].content.parts[0] === "sibling") {
          args.onEarlyStreamHandoff("sibling-chat");
          return { streamRequestId: "sibling-handle" };
        }
        callbacks = args;
        args.onEarlyStreamHandoff(chat);
        entered();
        return mode.startsWith("pending-") || mode.startsWith("eof-")
          ? handle : { streamRequestId: "original-handle" };
      },
      stopBehavior() {
        if (mode === "pending-stop") {
          stopEntered();
          return stopAck;
        }
      },
    });
    const { driver, startCalls, stopCalls } = env;
    let returned = false;
    const pending = driver.sendMessage({ lane_id: lane, prompt: "fixture", push_events: true })
      .then(result => { returned = true; return result; });
    await started;
    const sibling = await driver.sendMessage({ lane_id: "sibling", prompt: "sibling", wait_ms: 0 });
    const local = await driver.observeChat({ lane_id: lane, local_only: true });
    const { user_message_id: user, parent_message_id: parent } = local;
    const origin = { lane_id: lane, chat_id: chat, account_id: account, project_id: null,
      user_message_id: user, parent_message_id: parent, fresh_chat: true };
    assert.equal(user, startCalls[0].request.messages[0].id, mode);
    assert.equal(parent, startCalls[0].request.parent_message_id, mode);
    assert.equal((await driver.observeChat({ lane_id: lane, chat_id: chat })).state, "in_progress", mode);
    assert.equal((await driver.observeChat({ chat_id: chat })).state, "busy", mode);
    assert.deepEqual(await driver.observeChat({ ...origin, local_only: true }), local, mode);
    assert.equal((await driver.observeChat({ ...origin, parent_message_id: "wrong-parent" })).error,
      "dispatch_identity_changed", mode);
    assert.deepEqual(reads, [], mode);

    const stop = await driver.stopGeneration({ lane_id: lane, chat_id: chat });
    assert.equal(stop.state, "in_progress", mode);
    if (mode === "pending-stop") {
      assert.equal(stopCalls.length, 0, mode);
      offerHandle({ streamRequestId: "original-handle" });
      await stopping;
    }
    const stopCount = mode === "pending-handle" || mode.startsWith("eof-") ? 0 : 1;
    assert.equal(stopCalls.length, stopCount, mode);
    const active = await driver.observeChat(origin);
    assert.deepEqual([active.state, active.generating], ["in_progress", true], mode);
    assert.deepEqual(reads, [`${path}/stream_status`], mode);
    assert.equal(returned, false, mode);

    now += 6000;
    remoteStatus = "IDLE";
    graph = { conversation_id: chat, gizmo_id: null, current_node: user, mapping: {
      [parent]: { parent: null, message: null },
      [user]: { parent, message: { id: user, author: { role: "user" },
        content: { content_type: "text", parts: ["fixture"] } } },
    }};
    const inconclusive = await driver.observeChat(origin);
    assert.deepEqual([inconclusive.state, inconclusive.generating, inconclusive.assistant_text],
      ["unknown", false, ""], mode);
    assert.equal(returned, false, mode);
    const blocked = await driver.sendMessage({ chat_id: chat, lane_id: "blocked", prompt: "no replay" });
    assert.equal(blocked.executed, false, mode);
    assert.equal(blocked.error, "generation_already_active", mode);

    if (mode.startsWith("eof-") || mode === "pending-stop") {
      callbacks.onComplete({ reason: "eof" });
      await new Promise(setImmediate);
      assert.equal((await driver.observeChat({ ...origin, local_only: true })).state, "unknown", mode);
      assert.equal(returned, false, mode);
      const unresolved = await driver.sendMessage({ chat_id: chat, lane_id: "unresolved", prompt: "no replay" });
      assert.equal(unresolved.error, "response_pending_unknown", mode);
      assert.equal(unresolved.executed, false, mode);
    }

    now += 6000;
    graph.mapping[final.id] = { parent: user, message: final };
    graph.current_node = final.id;
    if (mode === "eof-callback") {
      callbacks.onUpdate({ type: "message", conversationId: chat, message: final });
      callbacks.onComplete({ reason: "done" });
    }
    const recovery = mode === "normal"
      ? { ...origin, user_message_id: undefined, control_user_message_id: user } : origin;
    const proof = await driver.observeChat(recovery);
    assert.equal(proof.state, mode === "stopped" ? "stopped" : "settled", mode);
    assert.equal(proof.message_id, mode === "callback-wins" ? "callback-answer" : final.id, mode);
    assert.equal(proof.assistant_text, mode === "stopped" ? "" : "ORIGINAL_FIXTURE_RESULT", mode);
    assert.deepEqual(await pending, proof, mode);
    const beforeLateCallbacks = env.streamUpdates.length;
    callbacks.onError({ responseStatus: 429, message: "late original error" });
    now += 2000;
    callbacks.onRecoverableError({ responseStatus: 429, responseHeaders: { "Retry-After": "60" } });
    callbacks.onTransportClose();
    callbacks.onEarlyStreamHandoff("foreign-chat");
    callbacks.onComplete({ reason: "eof" });
    offerHandle({ streamRequestId: "late-handle" });
    acknowledgeStop();
    await new Promise(setImmediate);
    assert.equal(env.streamUpdates.length, beforeLateCallbacks, mode);
    assert.equal((await driver.status({ account_only: true })).retry_after, undefined, mode);
    assert.deepEqual(await driver.observeChat(origin), proof, mode);
    assert.equal((await driver.observeChat({ lane_id: sibling.lane_id, local_only: true })).state, "in_progress", mode);
    assert.equal(startCalls.length, 2, mode);
    assert.equal(stopCalls.length, stopCount, mode);
    assert.deepEqual(env.cancelCalls, [], mode);
    const expectedReads = [`${path}/stream_status`, `${path}/stream_status`, path];
    if (mode !== "eof-callback") expectedReads.push(`${path}/stream_status`, path);
    assert.deepEqual(reads, expectedReads, mode);
  }
});

test("EOF before handoff keeps the admitted identity route open until the native handle returns", { timeout: 5000 }, async () => {
  for (const push_events of [true, false]) {
    let entered, offerHandle;
    const started = new Promise(resolve => { entered = resolve; });
    const handle = new Promise(resolve => { offerHandle = resolve; });
    const { driver, startCalls, identityUpdates } = createMockEnv({
      apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
      completionBehavior(args) {
        entered(args);
        return handle;
      },
    });
    const lane = "fresh-eof";
    let identityAtReturn;
    const pending = driver.sendMessage({ lane_id: lane, prompt: "fixture", wait_ms: 0, push_events })
      .then(result => {
        identityAtReturn = identityUpdates.at(-1);
        return result;
      });
    const callbacks = await started;
    callbacks.onComplete({ reason: "eof" });
    await new Promise(setImmediate);
    const local = await driver.observeChat({ lane_id: lane, local_only: true });
    assert.deepEqual([local.state, local.chat_id], ["unknown", null]);
    assert.equal(identityAtReturn, undefined);
    callbacks.onEarlyStreamHandoff("original-chat");
    assert.equal(identityUpdates.at(-1).chat_id, "original-chat");
    await new Promise(setImmediate);
    assert.equal(identityAtReturn, undefined);
    offerHandle({ streamRequestId: "original-handle" });
    const result = await pending;
    assert.deepEqual([result.state, result.chat_id, result.user_message_id, result.parent_message_id],
      ["unknown", "original-chat", local.user_message_id, local.parent_message_id]);
    assert.equal(identityAtReturn.kind, "conversation_identity");
    assert.equal(identityAtReturn.chat_id, result.chat_id);
    assert.equal(startCalls.length, 1);
  }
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
      "distinct-ids-with-equal-answer-text",
      [
        { id: "m1", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["First answer"] } },
        { id: "m2", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["First answer"] } },
        { id: "m3", author: { role: "assistant" }, channel: "final", status: "finished_successfully", content: { content_type: "text", parts: ["Second answer"] } },
      ],
      "First answer\n\nFirst answer\n\nSecond answer",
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
    const latest = latestPublicEvents(streamUpdates);
    const answers = [...latest.values()].filter(e=>e.item_kind==="answer" && e.committed);
    assert.equal(answers.map(e=>e.text).join("\n\n"),expectText,label);
    assert.equal(answers.length,label==="distinct-ids-with-equal-answer-text" ? 3 : expectText ? 1 : 0,label);
    if(label.startsWith("final->")) assert.ok(streamUpdates.some(e=>e.kind==="item_remove"&&e.item_id==="answer:m1"),label);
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
        async fetch(...args) {
          const isMe = JSON.stringify(args).includes("/me");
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
                      return { done: false, value: new TextEncoder().encode(JSON.stringify(isMe ? {account_id:"cold-account"} : { items: [{ gizmo: { id: "g-p-cold", display: { name: "ColdProj" } } }] })) };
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
    Date, AbortController, performance,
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
  const coldProj = await coldSandbox.__termuxChatGptDriver.listProjects({ limit: 10 }, Date.now() + 30_000);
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
    ["done", "in_progress", "settled"],
    ["done", "finished_partial_completion", "settled"],
    ["done", "future_status", "settled"],
    ["done", undefined, "settled"],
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
    const hasFinal=expected==="settled" && status==="finished_successfully";
    assert.equal(result.assistant_text,hasFinal ? "ANSWER" : "");
    if(expected==="settled") {
      assert.equal(!!result.output_unavailable,!hasFinal);
      assert.equal(result.items[0].kind,hasFinal?"answer":"partial_answer");
      assert.equal(result.items[0].text,"ANSWER");
    }
    assert.equal(streamUpdates.filter(e=>e.kind === "item_upsert" && e.item_kind === "answer" && e.committed).length,status==="finished_successfully" ? 1 : 0);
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
      assert.equal(result.detail,"native completion lacks authoritative terminal evidence (unadmitted)");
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
    const settled=["valid","later","unknown_later","submitted_prelude","earlier_partial","unknown_intermediate"].includes(mode);
    assert.equal(result.state,settled ? "settled" : ["stopped","stopped_success_shape"].includes(mode) ? "stopped" : "unknown",mode);
    assert.ok(!JSON.stringify(result).includes("HIDDEN_PAYLOAD"),mode);
    assert.ok(!JSON.stringify(result).includes("LATER_ANSWER"),mode);
    if (settled) {
      assert.equal(result.assistant_text,"ORIGINAL_ANSWER");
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
  // through Control.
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
    const expected = ["stopped_then_bookkeeping","active_then_stopped"].includes(mode)
      ? "stopped"
      : ["empty_finished","empty_done","earlier_active","usage_only"].includes(mode) ? "settled" : "unknown";
    assert.equal(r.state,expected,mode);
    if (["empty_finished","empty_done","usage_only"].includes(mode)) assert.equal(r.output_unavailable, true);
    if (mode === "usage_only") assert.equal(r.usage.total_tokens,2);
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


test("stage2 oversized project page must never prove absence", async () => {
  let pin;
  const env = createMockEnv({apiMap:{
    "GET /backend-api/me": {status:200,body:{account_id:"account-a"}},
    "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0": {status:200,body:opts=>{
      pin=opts.headers?.["X-OpenAI-Expected-Account-Id"];
      return {items:Array.from({length:51},(_,i)=>({id:`p${i}`,name:`Project ${i}`})),cursor:null};
    }},
    "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50": {status:200,body:opts=>{
      pin=opts.headers?.["X-OpenAI-Expected-Account-Id"];
      return {items:Array.from({length:51},(_,i)=>({id:`p${i}`,name:`Project ${i}`})),cursor:null};
    }},
  }});
  const result=await env.driver.listProjects({limit:100});
  assert.equal(result.state,"error",`state=${result.state}, count=${result.projects?.length}, cursor=${result.next_cursor}, pin=${pin}`);
  assert.equal(pin,"account-a");
});

function stage2Graph() {
  return {conversation_id:"stage2-chat",gizmo_id:"project-a",default_model_slug:"gpt-fixture-thinking",current_node:"a",mapping:{
    u:{parent:null,message:{id:"u",author:{role:"user"},content:{content_type:"text",parts:["test"]}}},
    a:{parent:"u",message:{id:"a",author:{role:"assistant"},channel:"final",status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["answer"]},metadata:{model_slug:"gpt-fixture-thinking",requested_model_slug:"gpt-fixture-thinking",thinking_effort:"max"}}}
  }};
}

test("stage2 explicit project mismatch without a caller account pin must reject before native effect", async () => {
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account-a"}},"GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()}}});
  const result=await env.driver.sendMessage({chat_id:"stage2-chat",project_id:"project-b",model:"auto",prompt:"next",wait_ms:1000});
  assert.equal(result.error,"pinned_project_mismatch",`outcome=${result.state}, native=${env.startCalls.length}, wire_project=${env.startCalls[0]?.request.gizmo_id}`);
  assert.equal(result.executed,false);
  assert.equal(env.startCalls.length,0);
});

test("stage2 genuine omission restores selected graph model and effort", async () => {
  const env=createMockEnv({preserveOmission:true,apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account-a"}},"GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()}}});
  const result=await env.driver.sendMessage({chat_id:"stage2-chat",prompt:"next",wait_ms:1000});
  assert.equal(result.state,"settled");
  assert.equal(env.startCalls[0].request.model,"gpt-fixture-thinking");
  assert.equal(env.startCalls[0].request.thinking_effort,"max");
});


const stage2Catalog = {
  models: [
    {slug:"z-older-thinking",reasoning_type:"reasoning"},
    {slug:"fixture-thinking",reasoning_type:"reasoning",default_thinking_effort:"standard"},
    {slug:"fixture-instant",reasoning_type:"none"},
    {slug:"hidden-thinking",reasoning_type:"reasoning",tags:["hidden"]},
  ],
  versions:[
    {id:"latest",intelligence_presets:[
      {lane:"thinking",model_slug:"fixture-thinking",thinking_effort:"standard",preset_type:"available"},
      {lane:"thinking",model_slug:"fixture-thinking",thinking_effort:"extended",preset_type:"available"},
      {lane:"instant",model_slug:"fixture-instant"},
      {lane:"thinking",model_slug:"hidden-thinking"},
    ]},
    {id:"old",picker_group:"older",intelligence_presets:[{lane:"thinking",model_slug:"z-older-thinking"}]},
  ],
};

const b3AccountHeader = "X-OpenAI-Expected-Account-Id";
const b3ModelsPersonal = "/backend-api/models?iim=false&include_icons=false&is_gizmo=false";
const b3ModelsProject = "/backend-api/models?iim=false&include_icons=false&is_gizmo=true";
const b3Sidebar = "/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";

function createB3Env({apiMap={}, now=()=>100000, completionBehavior, admissionBehavior}={}) {
  const requests=[];
  const env=createMockEnv({electron:true,preserveOmission:true,now,
    nativeIdentity:()=>({id:"account-a",userId:"display-a"}),nativeGuard:()=>"account-a",
    afterBackendCall:(url,opts)=>requests.push({
      request:`${(opts.method||"GET").toUpperCase()} ${url}`,
      headers:opts.headers?.[b3AccountHeader]==null?[]:[[b3AccountHeader,opts.headers[b3AccountHeader]]],
    }),apiMap,completionBehavior,admissionBehavior});
  return {...env,requests};
}

function assertB3Requests(env, paths) {
  assert.deepEqual(env.requests,paths.map(request=>({request,headers:[[b3AccountHeader,"account-a"]]})));
}

function b3Graph({chat="stage2-chat",project="project-a",model="fixture-thinking",effort="max"}={}) {
  return {conversation_id:chat,gizmo_id:project,default_model_slug:model,current_node:"a",mapping:{
    u:{parent:null,message:{id:"u",author:{role:"user"},content:{content_type:"text",parts:["test"]}}},
    a:{parent:"u",message:{id:"a",author:{role:"assistant"},channel:"final",status:"finished_successfully",end_turn:true,
      content:{content_type:"text",parts:["answer"]},metadata:{model_slug:model,requested_model_slug:model,thinking_effort:effort}}}
  }};
}

test("B3 rows 1-6, 10-11: exact fresh, project and utility REST request matrix", async () => {
  {
    const env=createB3Env();
    assert.equal((await env.driver.sendMessage({model:"gpt-6-2-thinking",prompt:"native",wait_ms:1000})).state,"settled");
    assertB3Requests(env,[]);
    assert.equal(env.startCalls.length,1);
  }
  {
    const env=createB3Env({apiMap:{["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog}}});
    assert.equal((await env.driver.sendMessage({prompt:"latest",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3ModelsPersonal]);
    assert.equal(env.startCalls.length,1);
  }
  {
    const env=createB3Env({apiMap:{["GET "+b3ModelsProject]:{status:200,body:stage2Catalog}}});
    assert.equal((await env.driver.sendMessage({project_id:"project-a",prompt:"project latest",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3ModelsProject]);
    assert.equal(env.startCalls.length,1);
    assert.equal(env.startCalls[0].request.gizmo_id,"project-a");
  }
  {
    const env=createB3Env({apiMap:{
      ["GET "+b3Sidebar]:{status:200,body:{items:[{id:"other",name:"Other"}],cursor:"page-2"}},
      ["GET "+b3Sidebar+"&cursor=page-2"]:{status:200,body:{items:[{id:"p-codex",name:"Codex"}],cursor:null}},
    }});
    const first=await env.driver.listProjects({limit:50});
    const second=await env.driver.listProjects({limit:50,cursor:first.next_cursor,expected_account_id:first.account_id});
    assert.equal(second.projects.find(p=>p.name==="Codex")?.id,"p-codex");
    assert.equal((await env.driver.sendMessage({project_id:"p-codex",model:"gpt-6-2-thinking",prompt:"named",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3Sidebar,"GET "+b3Sidebar+"&cursor=page-2"]);
    assert.equal(env.startCalls.length,1);
  }
  {
    const env=createB3Env({apiMap:{
      ["GET "+b3Sidebar]:{status:200,body:{items:[{id:"other",name:"Other"}],cursor:"page-2"}},
      ["GET "+b3Sidebar+"&cursor=page-2"]:{status:200,body:{items:[],cursor:null}},
      "POST /backend-api/projects":{status:200,body:{gizmo:{id:"created",name:"Requested"}}},
    }});
    const first=await env.driver.listProjects({limit:50});
    const second=await env.driver.listProjects({limit:50,cursor:first.next_cursor,expected_account_id:first.account_id});
    assert.equal(second.projects.length,0);
    const created=await env.driver.createProject({name:"Requested",expected_account_id:first.account_id});
    assert.equal(created.state,"ok");
    assert.equal((await env.driver.sendMessage({project_id:created.project_id,model:"gpt-6-2-thinking",prompt:"created",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3Sidebar,"GET "+b3Sidebar+"&cursor=page-2","POST /backend-api/projects"]);
    assert.equal(env.startCalls.length,1);
    assert.equal(env.startCalls[0].request.gizmo_id,"created");
  }
  {
    const env=createB3Env({apiMap:{
      ["GET "+b3Sidebar]:{status:200,body:{items:[{id:"p1",name:"Requested"},{id:"p2",name:"Requested"}],cursor:null}},
    }});
    const result=await env.driver.listProjects({limit:50});
    assert.equal(result.projects.filter(p=>p.name==="Requested").length,2);
    assertB3Requests(env,["GET "+b3Sidebar]);
    assert.equal(env.startCalls.length,0);
  }
  for (const utilityKind of ["title_gen","memories","guardian"]) {
    const env=createB3Env({apiMap:{["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog}}});
    assert.equal((await env.driver.sendMessage({lane_id:`b3-${utilityKind}`,model:"fixture",utility:true,temporary:true,prompt:"utility",wait_ms:1000})).state,"settled",utilityKind);
    assertB3Requests(env,["GET "+b3ModelsPersonal]);
    assert.equal(env.startCalls.length,1,utilityKind);
    const request=env.startCalls[0].request;
    assert.equal(request.model,"fixture-instant",utilityKind);
    assert.equal(request.history_and_training_disabled,true,utilityKind);
    assert.equal(request.is_do_not_remember,true,utilityKind);
    assert.equal(request.thinking_effort,undefined,utilityKind);
    assert.equal(request.gizmo_id,undefined,utilityKind);
    assert.equal(request.conversation_id,undefined,utilityKind);
  }
  {
    const env=createB3Env({apiMap:{["GET "+b3ModelsProject]:{status:200,body:stage2Catalog}}});
    assert.equal((await env.driver.sendMessage({model:"fixture",utility:true,project_id:"utility-project",prompt:"utility",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3ModelsProject]);
    assert.equal(env.startCalls.length,1);
    const request=env.startCalls[0].request;
    assert.equal(request.gizmo_id,"utility-project");
    assert.equal(request.model,"fixture-instant");
    assert.equal(request.history_and_training_disabled,undefined);
    assert.equal(request.is_do_not_remember,undefined);
  }
  {
    let now=100000;
    const env=createB3Env({now:()=>now,apiMap:{
      ["GET "+b3Sidebar]:{status:200,body:{items:[],cursor:"page-2"}},
      ["GET "+b3Sidebar+"&cursor=page-2"]:{status:200,body:{items:[],cursor:null}},
      "POST /backend-api/projects":{status:200,body:{gizmo:{id:"utility-created",name:"Utility"}}},
      ["GET "+b3ModelsProject]:{status:200,body:stage2Catalog},
    }});
    const first=await env.driver.listProjects({limit:50});
    now+=2000;
    const second=await env.driver.listProjects({limit:50,cursor:first.next_cursor,expected_account_id:first.account_id});
    const created=await env.driver.createProject({name:"Utility",expected_account_id:first.account_id});
    assert.equal(created.state,"ok");
    assert.equal((await env.driver.sendMessage({model:"fixture",utility:true,project_id:created.project_id,prompt:"named utility",wait_ms:1000})).state,"settled");
    assertB3Requests(env,["GET "+b3Sidebar,"GET "+b3Sidebar+"&cursor=page-2","POST /backend-api/projects","GET "+b3ModelsProject]);
    assert.equal(env.startCalls.length,1);
    assert.equal(env.startCalls[0].request.gizmo_id,"utility-created");
    assert.equal(env.startCalls[0].request.history_and_training_disabled,undefined);
  }
});

test("B3 rows 7-9, 12-13, 15: exact continuation, status, utility and cold-read counts", async () => {
  for (const [label,opts,effort] of [
    ["omitted",{},"max"],
    ["same-lane-high",{model:"fixture",reasoning_effort:"high"},"extended"],
    ["same-lane-max",{model:"fixture",reasoning_effort:"max"},"max"],
  ]) {
    const env=createB3Env({apiMap:{["GET /backend-api/conversation/stage2-chat"]:{status:200,body:b3Graph()}}});
    const result=await env.driver.sendMessage({...opts,chat_id:"stage2-chat",prompt:"continue",wait_ms:1000});
    assert.equal(result.state,"settled",`${label}: ${JSON.stringify(result)}; requests=${JSON.stringify(env.requests)}`);
    assertB3Requests(env,["GET /backend-api/conversation/stage2-chat"]);
    assert.equal(env.startCalls.length,1,label);
    assert.equal(env.startCalls[0].request.thinking_effort,effort,label);
  }
  for (const [label,graph,effort,model] of [
    ["thinking-to-zero",b3Graph(),"zero","fixture-instant"],
    ["zero-to-thinking",b3Graph({model:"fixture-instant",effort:"zero"}),"high","fixture-thinking"],
  ]) {
    const env=createB3Env({apiMap:{
      ["GET /backend-api/conversation/stage2-chat"]:{status:200,body:graph},
      ["GET "+b3ModelsProject]:{status:200,body:stage2Catalog},
    }});
    const result=await env.driver.sendMessage({chat_id:"stage2-chat",reasoning_effort:effort,prompt:"switch",wait_ms:1000});
    assert.equal(result.state,"settled",`${label}: ${JSON.stringify(result)}`);
    assertB3Requests(env,["GET /backend-api/conversation/stage2-chat","GET "+b3ModelsProject]);
    assert.equal(env.startCalls.length,1,label);
    assert.equal(env.startCalls[0].request.model,model,label);
  }
  {
    const env=createB3Env({apiMap:{["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog}}});
    assert.equal((await env.driver.status({account_only:true})).account.account_id,"account-a");
    assertB3Requests(env,[]);
    assert.equal((await env.driver.status({catalog_only:true})).account.account_id,"account-a");
    assertB3Requests(env,["GET "+b3ModelsPersonal]);
    assert.equal(env.startCalls.length,0);
  }
  {
    const env=createB3Env({apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"display-a",name:"Fixture"}},
      ["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog},
    }});
    const result=await env.driver.status();
    assert.equal(result.account.account_id,"account-a");
    assertB3Requests(env,["GET /backend-api/me","GET "+b3ModelsPersonal]);
    assert.equal(env.startCalls.length,0);
  }
  {
    const chat="cold-chat";
    const coldGraph=b3Graph({chat,project:null});
    coldGraph.mapping.r={id:"r",parent:null,message:null};
    coldGraph.mapping.u.parent="r";
    const env=createB3Env({apiMap:{
      [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:{status:"COMPLETE"}},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:coldGraph},
    }});
    const recovered=await env.driver.observeChat({lane_id:"b3-cold-lane",chat_id:chat,account_id:"account-a",
      project_id:null,user_message_id:"u",parent_message_id:"r"});
    assert.equal(recovered.state,"settled");
    assert.equal(recovered.lane_id,"b3-cold-lane");
    assertB3Requests(env,[`GET /backend-api/conversation/${chat}/stream_status`,`GET /backend-api/conversation/${chat}`]);
    assert.equal(env.startCalls.length,0);
  }
});

test("B3 in-flight coalescing shares identical scoped graph and catalog paths only", async () => {
  const graphEnv=createB3Env({apiMap:{["GET /backend-api/conversation/stage2-chat"]:{status:200,body:b3Graph()}}});
  const graphs=await Promise.all([1,2].map(()=>graphEnv.driver.readChat({chat_id:"stage2-chat",verify_account:true,expected_account_id:"account-a"})));
  assert.ok(graphs.every(result=>result.state==="ok"));
  assertB3Requests(graphEnv,["GET /backend-api/conversation/stage2-chat"]);

  // Distinct account scopes never coalesce in-flight reads.
  const isoCalls=[];
  const isoEnv=createMockEnv({electron:true,nativeIdentity:()=>null,
    afterBackendCall:(url,opts)=>isoCalls.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),apiMap:{
      "GET /backend-api/conversation/stage2-chat":{status:200,body:opts=>b3Graph({
        chat:"stage2-chat",project:opts.headers?.["X-OpenAI-Expected-Account-Id"]==="account-b"?"project-b":"project-a"
      })},
    }});
  const [r1,r2]=await Promise.all([
    isoEnv.driver.readChat({chat_id:"stage2-chat",verify_account:true,expected_account_id:"account-a"}),
    isoEnv.driver.readChat({chat_id:"stage2-chat",verify_account:true,expected_account_id:"account-b"}),
  ]);
  assert.equal(r1.state,"ok");
  assert.equal(r2.state,"ok");
  assert.equal(r1.gizmo_id,"project-a");
  assert.equal(r2.gizmo_id,"project-b");
  assert.deepEqual(isoCalls,[["/backend-api/conversation/stage2-chat","account-a"],["/backend-api/conversation/stage2-chat","account-b"]]);

  const catalogEnv=createB3Env({apiMap:{
    ["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog},
    ["GET "+b3ModelsProject]:{status:200,body:stage2Catalog},
  }});
  const results=await Promise.all([
    catalogEnv.driver.sendMessage({lane_id:"b3-personal-1",prompt:"one",wait_ms:1000}),
    catalogEnv.driver.sendMessage({lane_id:"b3-personal-2",prompt:"two",wait_ms:1000}),
    catalogEnv.driver.sendMessage({lane_id:"b3-project",project_id:"project-a",prompt:"three",wait_ms:1000}),
  ]);
  assert.ok(results.every(result=>result.state==="settled"));
  assertB3Requests(catalogEnv,["GET "+b3ModelsPersonal,"GET "+b3ModelsProject]);
  assert.equal(catalogEnv.startCalls.length,3);
});

test("stage2 explicit native intent needs no catalog; latest omission uses scoped picker, not slug order", async () => {
  let time=100000;
  const calls=[];
  const env=createMockEnv({preserveOmission:true,now:()=>time,afterBackendCall:(url,opts)=>calls.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:stage2Catalog},
  }});
  assert.equal((await env.driver.sendMessage({model:"gpt-6-2-thinking",reasoning_effort:"max",prompt:"explicit",wait_ms:1000})).state,"settled");
  assert.deepEqual(calls.map(x=>x[0]),["/backend-api/me"]);
  time+=5000;
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"explicit auto",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[1].request.model,"auto");
  assert.equal(env.startCalls[1].request.thinking_effort,undefined);
  time+=5000;
  const result=await env.driver.sendMessage({prompt:"omitted",wait_ms:1000});
  assert.equal(result.state,"settled");
  assert.equal(env.startCalls[2].request.model,"fixture-thinking");
  assert.equal(env.startCalls[2].request.thinking_effort,"standard");
  assert.equal(result.selected_model,"fixture-thinking");
  assert.equal(result.selected_effort,"standard");
  assert.equal(calls.filter(x=>x[0].includes("/models?")).length,1);
  assert.equal(calls.at(-1)[1],"account-a");
});

test("stage2 explicit family maps only live eligible variant; utility instant remains separate", async () => {
  const env=createMockEnv({preserveOmission:true,apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:stage2Catalog},
  }});
  assert.equal((await env.driver.sendMessage({model:"fixture",reasoning_effort:"high",prompt:"family",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[0].request.model,"fixture-thinking");
  assert.equal(env.startCalls[0].request.thinking_effort,"extended");
  assert.equal((await env.driver.sendMessage({model:"nonexistent-family",reasoning_effort:"high",prompt:"invalid",wait_ms:1000})).error,"model_selection_unavailable");
  assert.equal(env.startCalls.length,1);
  assert.equal((await env.driver.sendMessage({model:"unknown-family",utility:true,temporary:true,prompt:"utility",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[1].request.model,"fixture-instant");
  assert.equal(env.startCalls[1].request.thinking_effort,undefined);
});

test("stage2 missing picker or prior intent rejects without fallback", async () => {
  const env=createMockEnv({preserveOmission:true,apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:{models:stage2Catalog.models}},
    "GET /backend-api/conversation/stage2-chat":{status:200,body:{current_node:"a",mapping:{a:{parent:null,message:{id:"a",author:{role:"assistant"},status:"finished_successfully",content:{content_type:"text",parts:["ok"]}}}}}},
  }});
  for (const args of [{},{chat_id:"stage2-chat"}]) {
    const result=await env.driver.sendMessage({...args,prompt:"omission",wait_ms:1000});
    assert.equal(result.error,"model_selection_unavailable");
    assert.equal(result.executed,false);
  }
  assert.equal(env.startCalls.length,0);
});

test("stage2 malformed pages, absent full cursor and account switch cannot justify creation", async () => {
  const page="GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=2";
  let active="account-a";
  let pageBody={items:[{id:"p1",name:"one"},{id:"p2",name:"two"}]};
  let effectCount=0;
  const pins=[];
  const env=createMockEnv({apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({account_id:active})},
    [page]:{status:200,body:opts=>{pins.push(opts.headers?.["X-OpenAI-Expected-Account-Id"]);return pageBody;}},
    [page+"&cursor=next"]:{status:409,body:opts=>{pins.push(opts.headers?.["X-OpenAI-Expected-Account-Id"]);return {error:"account_changed"};}},
    "POST /backend-api/projects":{status:409,body:opts=>{pins.push(opts.headers?.["X-OpenAI-Expected-Account-Id"]);if(pins.at(-1)===active)effectCount++;return {error:"account_changed"};}},
  }});
  assert.equal((await env.driver.listProjects({limit:2})).error,"project_list_invalid");
  pageBody={items:[{id:"p1",name:"one"},{}],cursor:null};
  assert.equal((await env.driver.listProjects({limit:2})).error,"project_list_invalid");
  pageBody={items:[{id:"p1",name:"one"}],cursor:"next"};
  const first=await env.driver.listProjects({limit:2});
  assert.equal(first.account_id,"account-a");
  active="account-b";
  assert.equal((await env.driver.listProjects({limit:2,cursor:first.next_cursor,expected_account_id:first.account_id})).state,"error");
  assert.equal((await env.driver.createProject({name:"new",expected_account_id:first.account_id})).state,"error");
  assert.equal(effectCount,0);
  assert.ok(pins.every(pin=>pin==="account-a"));
});

test("stage2 uncertain create and Retry-After never automatically repeat effects", async () => {
  let posts=0;
  const env=createMockEnv({apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
    "POST /backend-api/projects":{status:503,headers:{"retry-after":"17"},body:()=>{posts++;return {error:"lost"};}},
  }});
  const result=await env.driver.createProject({name:"new"});
  assert.equal(result.state,"error");
  assert.equal(result.creation_outcome,"unknown");
  assert.equal(result.retry_after,"17");
  assert.equal((await env.driver.createProject({name:"other"})).error,"backend_http_429");
  assert.equal(posts,1);
});

test("project deadline distinguishes account rejection, read timeout and a lost create reply", async () => {
  let now = 100_000;
  let releaseAccount;
  const accountWait = new Promise(resolve => { releaseAccount = resolve; });
  const noReply = new Promise(() => {});
  const paths = [];
  const sidebar = "/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  const env = createMockEnv({electron:true, now: () => now, monotonic: () => performance.now(), afterBackendCall: url => paths.push(url), apiMap:{
    "GET /backend-api/me": {status:200, body:{account_id:"account-a"}, wait:accountWait},
    ["GET " + sidebar]: {status:200, body:{items:[]}, wait:noReply},
    "POST /backend-api/projects": {status:200, body:{gizmo:{id:"created"}}, wait:noReply},
  }});
  const budgetMs = 30;
  const name = "Fixture";
  const unpinned = await env.driver.createProject({name}, now + budgetMs);
  assert.equal(unpinned.error,"project_deadline_exceeded");
  assert.equal(unpinned.phase,"account");
  assert.equal(unpinned.creation_outcome,"rejected");
  releaseAccount();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(paths,["/backend-api/me"],"late account resolution must not start a POST");

  const expected_account_id = "account-a";
  const listed = await env.driver.listProjects({expected_account_id}, now + budgetMs);
  assert.equal(listed.error,"project_deadline_exceeded");
  assert.equal(listed.phase,"list");
  assert.equal(listed.creation_outcome,undefined);

  const created = await env.driver.createProject({name, expected_account_id}, now + budgetMs);
  assert.equal(created.error,"project_deadline_exceeded");
  assert.equal(created.phase,"create");
  assert.equal(created.creation_outcome,"unknown");
  assert.deepEqual(paths,["/backend-api/me",sidebar,"/backend-api/projects"]);
});

test("AppHost stalled 429 body preserves the header and receipt-time cooldown", async () => {
  let now = 100_000;
  const paths = [];
  const sidebar = "/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  const env = createMockEnv({electron:true, now:() => now, monotonic:() => performance.now(),
    afterBackendCall: url => paths.push(url), apiMap:{
      "POST /backend-api/projects": {status:429, bodyWait:new Promise(() => {}),
        headers:{"Retry-After":"17"}},
      ["GET " + sidebar]: {status:200, body:{items:[]}},
    },
  });
  const pin = {expected_account_id:"account-a"};
  const pending = env.driver.createProject({...pin, name:"Fixture"}, now + 35);
  setTimeout(() => { now += 1_000; }, 15);
  const result = await pending;
  assert.equal(result.error, "project_deadline_exceeded");
  assert.equal(result.creation_outcome, "unknown");
  assert.equal(result.retry_after, "17");
  assert.equal((await env.driver.listProjects(pin)).retry_after, "16");
  assert.deepEqual(paths, ["/backend-api/projects"]);
  now += 16_000;
  assert.equal((await env.driver.listProjects(pin)).state, "ok");
  assert.deepEqual(paths, ["/backend-api/projects", sidebar]);
});

test("project expiration includes renderer delay and rejects a late browser result", async () => {
  let now = 100_075, mono = 75;
  const expiresAt = 100_100;
  const paths = [];
  const sidebar = "/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  const env = createMockEnv({now: () => now, monotonic: () => mono,
    afterBackendCall: url => paths.push(url), apiMap: {
      "GET /backend-api/me": {status:200, body:{account_id:"account-a"}},
      ["GET " + sidebar]: {status:200, body:() => {
        mono += 26;
        return {items:[]};
      }},
    },
  });
  const listed = await env.driver.listProjects({}, expiresAt);
  assert.equal(listed.error, "project_deadline_exceeded");
  assert.equal(listed.phase, "list");
  now = expiresAt;
  const expired = await env.driver.createProject({name:"Fixture"}, expiresAt);
  assert.equal(expired.creation_outcome, "rejected");
  assert.deepEqual(paths, ["/backend-api/me", sidebar]);
});

test("project pacing abort releases its slot and discards the earlier successful /me header", async () => {
  let now = 100_000;
  const paths = [];
  const sidebar = "/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  const env = createMockEnv({electron:true, now:() => now, afterBackendCall: url => paths.push(url), apiMap: {
    "GET /backend-api/me": {status:200, headers:{"Retry-After":"17"}, body:{account_id:"account-a"}},
    ["GET " + sidebar]: {status:200, body:{items:[]}},
  }});
  const pin = {expected_account_id:"account-a"};
  for (let i = 0; i < 5; i++) assert.equal((await env.driver.listProjects(pin)).state, "ok");
  const limited = await env.driver.listProjects({}, now + 20);
  assert.equal(limited.error, "project_deadline_exceeded");
  assert.equal(limited.phase, "list");
  assert.equal(limited.retry_after, undefined);
  assert.deepEqual(paths, [...Array(5).fill(sidebar), "/backend-api/me"]);
  now += 2000;
  assert.equal((await env.driver.listProjects(pin)).state, "ok");
  assert.deepEqual(paths, [...Array(5).fill(sidebar), "/backend-api/me", sidebar]);
});

test("stage2 account-scoped concurrent graph reads coalesce only identical scope and in-flight", async () => {
  let reads=0;
  const env=createMockEnv({apiMap:{
    "GET /backend-api/me":{status:200,body:opts=>({account_id:opts.headers?.["X-OpenAI-Expected-Account-Id"]||"account-a"})},
    "GET /backend-api/conversation/stage2-chat":{status:200,body:()=>{reads++;return stage2Graph();}},
  }});
  await env.driver.status({account_only:true});
  await Promise.all([1,2].map(()=>env.driver.readChat({chat_id:"stage2-chat",verify_account:true,expected_account_id:"account-a"})));
  assert.equal(reads,1);
  await env.driver.readChat({chat_id:"stage2-chat",verify_account:true,expected_account_id:"account-a"});
  assert.equal(reads,2);
});

test("stage2 stale account hint is reverified before an unbound or pinned send", async () => {
  let time=100000,account="account-a";
  const env=createMockEnv({now:()=>time,apiMap:{"GET /backend-api/me":{status:200,body:()=>({account_id:account})}}});
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"first",wait_ms:1000})).account_id,"account-a");
  account="account-b";time+=5000;
  const stale=await env.driver.sendMessage({expected_account_id:"account-a",model:"auto",prompt:"pinned",wait_ms:1000});
  assert.equal(stale.error,"pinned_account_mismatch");
  assert.equal(stale.executed,false);
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"unbound",wait_ms:1000})).account_id,"account-b");
  assert.deepEqual(env.startCalls.map(c=>c.expectedAccountId),["account-a","account-b"]);
});

test("stage2 same-family omission retains prior native variant; explicit auto does not inherit effort", async () => {
  const env=createMockEnv({preserveOmission:true,apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
    "GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()},
  }});
  assert.equal((await env.driver.sendMessage({chat_id:"stage2-chat",model:"gpt-fixture",prompt:"same family",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[0].request.model,"gpt-fixture-thinking");
  assert.equal(env.startCalls[0].request.thinking_effort,"max");
  assert.equal((await env.driver.sendMessage({chat_id:"stage2-chat",model:"auto",prompt:"auto",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[1].request.model,"auto");
  assert.equal(env.startCalls[1].request.thinking_effort,undefined);
  for (const fields of [{model:""},{model:42},{reasoning_effort:42},{reasoning_effort:" "}]) {
    const result=await env.driver.sendMessage({...fields,prompt:"malformed",wait_ms:1000});
    assert.equal(result.executed,false);
  }
  assert.equal(env.startCalls.length,2);
});

test("stage2 same-family explicit effort reuses graph lane without models; switches use picker", async () => {
  const catalog={models:[
    {slug:"gpt-6-2-thinking",reasoning_type:"reasoning"},
    {slug:"gpt-6-2-instant",reasoning_type:"none"},
  ],versions:[{id:"current",intelligence_presets:[
    {lane:"thinking",model_slug:"gpt-6-2-thinking",thinking_effort:"extended",preset_type:"available"},
    {lane:"thinking",model_slug:"gpt-6-2-thinking",thinking_effort:"max",preset_type:"available"},
    {lane:"instant",model_slug:"gpt-6-2-instant",preset_type:"available"},
  ]}]};
  const cases=[
    {prior:"gpt-6-2-thinking",fields:{model:"gpt-6-2",reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended"},
    {prior:"gpt-6-2-thinking",fields:{model:"gpt-6-2",reasoning_effort:"max"},model:"gpt-6-2-thinking",effort:"max"},
    {prior:"gpt-6-2-thinking",fields:{reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended"},
    {prior:"gpt-6-2-instant",fields:{model:"gpt-6-2",reasoning_effort:"none"},model:"gpt-6-2-instant"},
    {prior:"gpt-6-2-instant",fields:{model:"gpt-6-2",reasoning_effort:"zero"},model:"gpt-6-2-instant"},
    {prior:"gpt-6-2-thinking",fields:{model:"gpt-6-2",reasoning_effort:"none"},model:"gpt-6-2-instant",picker:true},
    {prior:"gpt-6-2-thinking",fields:{reasoning_effort:"zero"},model:"gpt-6-2-instant",picker:true},
    {prior:"gpt-6-2-instant",fields:{model:"gpt-6-2",reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended",picker:true},
    {prior:"gpt-6-2-instant",fields:{reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended",picker:true},
    {prior:"gpt-6-2",fields:{model:"gpt-6-2",reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended",picker:true},
    {prior:"gpt-6-2",fields:{reasoning_effort:"high"},model:"gpt-6-2-thinking",effort:"extended",picker:true},
  ];
  for (const c of cases) {
    const graph=stage2Graph();
    graph.default_model_slug=c.prior;
    graph.mapping.a.message.metadata={model_slug:c.prior,requested_model_slug:c.prior,thinking_effort:"max"};
    const paths=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"account-a",userId:"display"}),nativeGuard:()=>"account-a",
      preserveOmission:true,afterBackendCall:url=>paths.push(url),apiMap:{
        "GET /backend-api/conversation/stage2-chat":{status:200,body:graph},
        "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=true":{status:200,body:catalog},
      }});
    const result=await env.driver.sendMessage({...c.fields,chat_id:"stage2-chat",project_id:"project-a",
      expected_account_id:"account-a",prompt:"continue",wait_ms:1000});
    assert.equal(result.state,"settled",JSON.stringify(c));
    assert.deepEqual(paths,c.picker ? ["/backend-api/conversation/stage2-chat","/backend-api/models?iim=false&include_icons=false&is_gizmo=true"] :
      ["/backend-api/conversation/stage2-chat"],JSON.stringify(c));
    assert.equal(env.startCalls.length,1,JSON.stringify(c));
    assert.equal(env.startCalls[0].request.model,c.model,JSON.stringify(c));
    assert.equal(env.startCalls[0].request.thinking_effort,c.effort,JSON.stringify(c));
  }
  // Native effort refusal on same-lane continuation preserves error without replay or extra reads.
  const refuseGraph=stage2Graph();
  refuseGraph.default_model_slug="gpt-6-2-thinking";
  refuseGraph.mapping.a.message.metadata={model_slug:"gpt-6-2-thinking",requested_model_slug:"gpt-6-2-thinking"};
  const refusePaths=[];
  const refuseEnv=createMockEnv({electron:true,nativeIdentity:()=>({id:"account-a",userId:"display"}),nativeGuard:()=>"account-a",
    preserveOmission:true,afterBackendCall:url=>refusePaths.push(url),apiMap:{
      "GET /backend-api/conversation/stage2-chat":{status:200,body:refuseGraph},
    },completionBehavior(){
      throw Object.assign(Error("unsupported effort"),{responseStatus:400,errorCode:"invalid_reasoning_effort"});
    }});
  const refused=await refuseEnv.driver.sendMessage({model:"gpt-6-2",reasoning_effort:"ultra",chat_id:"stage2-chat",
    project_id:"project-a",expected_account_id:"account-a",prompt:"continue",wait_ms:1000});
  assert.equal(refused.state,"unknown");
  assert.equal(refused.error,"invalid_reasoning_effort");
  assert.equal(refuseEnv.startCalls.length,1);
  assert.deepEqual(refusePaths,["/backend-api/conversation/stage2-chat"]);
  // Bare-only catalog cannot bypass picker on a lane switch; non-family native slugs stay direct.
  const bareEnv=createMockEnv({electron:true,nativeIdentity:()=>({id:"account-a",userId:"display"}),nativeGuard:()=>"account-a",
    preserveOmission:true,apiMap:{
      "GET /backend-api/conversation/stage2-chat":{status:200,body:refuseGraph},
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=true":{status:200,body:{models:[{slug:"gpt-6-2"}],versions:[]}},
    }});
  const switched=await bareEnv.driver.sendMessage({reasoning_effort:"none",chat_id:"stage2-chat",
    project_id:"project-a",expected_account_id:"account-a",prompt:"switch",wait_ms:1000});
  assert.equal(switched.state,"rejected");
  assert.equal(switched.error,"model_selection_unavailable");
  assert.equal(bareEnv.startCalls.length,0);
});

test("stage2 canonical account pin stays unchanged at every project and send effect", async () => {
  let active="account-a", time=100000;
  const effects=[];
  const guard=opts=>{
    const pin=opts.headers?.["X-OpenAI-Expected-Account-Id"];
    if (pin!==active) throw Error("native account changed");
    effects.push(pin);
  };
  const env=createMockEnv({now:()=>time,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({id:"user-same",account_id:active})},
    "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=2":{status:200,body:opts=>{guard(opts);return {items:[],cursor:"next"};}},
    "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=2&cursor=next":{status:200,body:opts=>{guard(opts);return {items:[],cursor:null};}},
    "GET /backend-api/gizmos/project/conversations?limit=20":{status:200,body:opts=>{guard(opts);return {items:[],cursor:null};}},
    "POST /backend-api/projects":{status:200,body:opts=>{guard(opts);return {gizmo:{id:"project",name:"fixture"}};}},
    "GET /backend-api/conversation/stage2-chat":{status:200,body:opts=>{guard(opts);return stage2Graph();}},
  }});
  const first=await env.driver.listProjects({limit:2});
  assert.equal(first.account_id,"account-a");
  const good={expected_account_id:first.account_id};
  assert.equal((await env.driver.readProject({...good,project_id:"project",limit:20})).state,"ok");
  assert.equal((await env.driver.createProject({...good,name:"fixture"})).state,"ok");
  assert.equal((await env.driver.sendMessage({...good,model:"auto",prompt:"first",wait_ms:1000})).state,"settled");
  const count=effects.length;
  active="account-b";time+=5000;
  for (const pin of ["account-a","user-same"]) {
    const scope={expected_account_id:pin};
    assert.equal((await env.driver.listProjects({...scope,limit:2,cursor:"next"})).state,"error");
    assert.equal((await env.driver.createProject({...scope,name:"other"})).state,"error");
    assert.equal((await env.driver.readProject({...scope,project_id:"project",limit:20})).state,"error");
    assert.equal((await env.driver.readChat({...scope,chat_id:"stage2-chat"})).state,"error");
    assert.equal((await env.driver.sendMessage({...scope,model:"auto",prompt:"rejected",wait_ms:1000})).executed,false);
  }
  assert.equal(effects.length,count);
  assert.deepEqual(env.startCalls.map(x=>x.expectedAccountId),["account-a"]);
});

test("stage2 picker selects eligible tuples, never unavailable default, family or utility Auto", async () => {
  const catalog={models:[
    {slug:"x-thinking",reasoning_type:"reasoning",default_thinking_effort:"max"},
    {slug:"x-instant",reasoning_type:"none"},{slug:"auto",reasoning_type:"auto"},
    {slug:"y-instant",reasoning_type:"none"},
  ],versions:[{id:"first",intelligence_presets:[
    {lane:"thinking",model_slug:"x-thinking",thinking_effort:"max",preset_type:"unavailable"},
    {lane:"thinking",model_slug:"x-thinking",thinking_effort:"standard",preset_type:"available"},
    {lane:"instant",model_slug:"x-instant",preset_type:"unavailable"},
    {lane:"instant",model_slug:"auto",preset_type:"available"},
  ]},{id:"older",picker_group:"older",intelligence_presets:[{lane:"instant",model_slug:"y-instant",preset_type:"available"}]}]};
  for (const [fields,expected] of [
    [{},["x-thinking","standard"]],
    [{model:"x"},["x-thinking","standard"]],
    [{model:"x",reasoning_effort:"medium"},["x-thinking","standard"]],
    [{model:"x",reasoning_effort:"max"},null],
    [{model:"x",reasoning_effort:"none"},null],
    [{model:"x",utility:true,temporary:true},null],
    [{model:"other",utility:true,temporary:true},null],
    [{model:"y",utility:true,temporary:true},["y-instant",undefined]],
    [{model:"x-thinking",reasoning_effort:"max"},["x-thinking","max"]],
  ]) {
    const calls=[];
    const env=createMockEnv({preserveOmission:true,afterBackendCall:(url)=>calls.push(url),apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"account-a"}},
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:catalog},
    }});
    const result=await env.driver.sendMessage({...fields,prompt:"fixture",wait_ms:1000});
    if(expected) {
      assert.equal(result.state,"settled",JSON.stringify(fields));
      assert.deepEqual([env.startCalls[0].request.model,env.startCalls[0].request.thinking_effort],expected);
    } else {
      assert.equal(result.error,"model_selection_unavailable",JSON.stringify(fields));
      assert.equal(result.executed,false);
      assert.equal(env.startCalls.length,0);
    }
    assert.equal(calls.filter(url=>url.includes("/models?")).length,fields.model==="x-thinking"?0:1);
  }
});

test("stage2 native version order and explicit configurable effort evidence", async () => {
  const catalog={models:[
    {slug:"first-thinking",reasoning_type:"reasoning",configurable_thinking_effort:true,thinking_efforts:[{thinking_effort:"extended"}]},
    {slug:"later-thinking",reasoning_type:"reasoning"},
  ],versions:[
    {id:"first",intelligence_presets:[{lane:"thinking",model_slug:"first-thinking",preset_type:"available"}]},
    {id:"latest",intelligence_presets:[{lane:"thinking",model_slug:"later-thinking",thinking_effort:"max",preset_type:"available"}]},
  ]};
  for (const [fields,wire] of [
    [{},["first-thinking",undefined]],
    [{model:"first",reasoning_effort:"high"},["first-thinking","extended"]],
    [{model:"first",reasoning_effort:"max"},null],
  ]) {
    const env=createMockEnv({preserveOmission:true,apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"a"}},
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:catalog},
    }});
    const res=await env.driver.sendMessage({...fields,prompt:"fixture",wait_ms:1000});
    if(wire) {
      assert.equal(res.state,"settled");
      assert.deepEqual([env.startCalls[0].request.model,env.startCalls[0].request.thinking_effort],wire);
    } else {
      assert.equal(res.error,"model_selection_unavailable");
      assert.equal(env.startCalls.length,0);
    }
  }
});


test("stage2 mini family uses its native lane and utility cannot use mini", async () => {
  const catalog={models:[{slug:"x-t-mini",reasoning_type:"reasoning"},{slug:"x-mini",reasoning_type:"none"}],
    versions:[{id:"first",intelligence_presets:[
      {lane:"thinking_mini",model_slug:"x-t-mini",thinking_effort:"standard",preset_type:"available"},
      {lane:"instant",model_slug:"x-mini",preset_type:"available"},
    ]}]};
  const env=createMockEnv({preserveOmission:true,apiMap:{
    "GET /backend-api/me":{status:200,body:{account_id:"a"}},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:catalog},
  }});
  assert.equal((await env.driver.sendMessage({model:"x-mini",reasoning_effort:"medium",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[0].request.model,"x-t-mini");
  assert.equal(env.startCalls[0].request.thinking_effort,"standard");
  assert.equal((await env.driver.sendMessage({model:"x-mini",reasoning_effort:"none",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.equal(env.startCalls[1].request.model,"x-mini");
  assert.equal(env.startCalls[1].request.thinking_effort,undefined);
  assert.equal((await env.driver.sendMessage({model:"x-mini",utility:true,prompt:"fixture",wait_ms:1000})).error,"model_selection_unavailable");
  assert.equal(env.startCalls.length,2);
});


test("stage2 request optimization: native account read costs no REST and remains live", async () => {
  let active="account-a", time=100000;
  const paths=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:active,userId:"display-user"}),nativeGuard:()=>active,
    preserveOmission:true,now:()=>time,afterBackendCall:(url)=>paths.push(url),apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({id:"display-user",name:"fixture",account_id:active})},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:stage2Catalog},
    "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=true":{status:200,body:stage2Catalog},
    "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50":{status:200,body:{items:[{id:"project-a",name:"Fixture"}],cursor:null}},
    "GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()},
  }});
  assert.equal((await env.driver.status({account_only:true})).account.account_id,"account-a");
  assert.deepEqual(paths,[]);
  const p=await env.driver.listProjects();
  assert.equal(p.account_id,"account-a");
  const newTurn=await env.driver.sendMessage({expected_account_id:p.account_id,project_id:p.projects[0].id,model:"fixture-thinking",reasoning_effort:"max",prompt:"fixture",wait_ms:1000});
  assert.equal(newTurn.state,"settled");
  assert.deepEqual(paths,["/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50"]);
  time+=5000;
  assert.equal((await env.driver.sendMessage({chat_id:"stage2-chat",expected_account_id:"account-a",project_id:"project-a",prompt:"resume",wait_ms:1000})).state,"settled");
  assert.equal(paths.at(-1),"/backend-api/conversation/stage2-chat");
  assert.equal(env.startCalls.at(-1).request.thinking_effort,"max");
  assert.equal(paths.length,2);
  time+=5000;
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.equal(paths.length,2);
  time+=5000;
  const omitted=await env.driver.sendMessage({prompt:"fixture",wait_ms:1000});
  assert.equal(omitted.state,"settled");
  assert.equal(omitted.selected_effort,"standard");
  assert.equal(paths.filter(p=>p.includes("/models?")).length,1);
  time+=5000;
  const utility=await env.driver.sendMessage({model:"fixture",utility:true,temporary:true,prompt:"fixture",wait_ms:1000});
  assert.equal(utility.state,"settled");
  assert.equal(utility.selected_model,"fixture-instant");
  assert.equal(paths.filter(p=>p.includes("/models?")).length,2);
  time+=5000;
  const catalog=await env.driver.status({catalog_only:true});
  assert.equal(catalog.account.account_id,"account-a");
  assert.ok(catalog.models.length);
  assert.equal(paths.filter(p=>p.includes("/models?")).length,3);
  assert.equal(paths.filter(p=>p.endsWith("/me")).length,0);
  active="account-b";
  assert.equal((await env.driver.status({account_only:true})).account.account_id,"account-b");
  const wrong=await env.driver.sendMessage({expected_account_id:"account-a",model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(wrong.error,"pinned_account_mismatch");
  assert.equal(wrong.executed,false);
  assert.equal((await env.driver.sendMessage({expected_account_id:"display-user",model:"auto",prompt:"fixture",wait_ms:1000})).executed,false);
  assert.equal(env.startCalls.length,5);
});

test("stage2 native effect guard is final authority even with stale renderer state or absent local identity", async () => {
  let tokenAccount="account-a", time=100000;
  const paths=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"account-a",userId:"display"}),nativeGuard:()=>tokenAccount,
    now:()=>time,afterBackendCall:(url)=>paths.push(url),apiMap:{
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=2":{status:200,body:{items:[{id:"p",name:"Fixture"}],cursor:"page2"}},
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=2&cursor=page2":{status:200,body:{items:[],cursor:null}},
      "GET /backend-api/gizmos/p/conversations?limit=20":{status:200,body:{items:[],cursor:null}},
      "POST /backend-api/projects":{status:200,body:{gizmo:{id:"new-p",name:"Fixture"}}},
      "GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()},
    }});
  const first=await env.driver.listProjects({limit:2});
  assert.equal(first.account_id,"account-a");
  tokenAccount="account-b";time+=5000;
  for (const [method,args] of [
    ["listProjects",{limit:2,cursor:"page2"}],
    ["createProject",{name:"Fixture"}],
    ["readProject",{project_id:"p",limit:20}],
    ["readChat",{chat_id:"stage2-chat"}],
  ]) {
    assert.equal((await env.driver[method]({...args,expected_account_id:"account-a"})).state,"error");
  }
  assert.equal(paths.length,1,"no wrong-account backend reads or create");
  const r=await env.driver.sendMessage({expected_account_id:"account-a",model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(r.state,"unknown","guard failure after possible ACK must remain unresolved");
  assert.equal(env.startCalls.length,0);
  assert.equal(env.nativeAttempts.length,1);
  assert.equal(env.guardRejects.length,5);
  assert.ok(env.guardRejects.every(x=>x.pin==="account-a"));
  const noAtom=createMockEnv({electron:true,nativeGuard:()=>"account-b",afterBackendCall:(url)=>paths.push(url),apiMap:{}});
  const rejected=await noAtom.driver.sendMessage({expected_account_id:"display",model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(rejected.state,"unknown");
  assert.equal(noAtom.startCalls.length,0);
  assert.deepEqual(noAtom.nativeAttempts,["display"]);
  assert.equal(paths.length,1);
  for(const invalid of [""," ","a/b","a\\b",42,{}, ".", ".."]) {
    const rr=await noAtom.driver.sendMessage({expected_account_id:invalid,model:"auto",prompt:"fixture",wait_ms:1000});
    assert.equal(rr.error,"invalid_expected_account_id");
    assert.equal(rr.executed,false);
    assert.equal((await noAtom.driver.createProject({expected_account_id:invalid,name:"Fixture"})).error,"invalid_expected_account_id");
  }
  assert.equal(noAtom.nativeAttempts.length,1);
});

test("stage2 native identity is not re-resolved to a different account after picker or ACK", async () => {
  let token="a";
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"u"}),nativeGuard:()=>token,
    admissionBehavior:(_event,ack)=>{ack();token="b";},
    apiMap:{"GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:stage2Catalog}},
  });
  const r=await env.driver.sendMessage({model:"fixture",reasoning_effort:"medium",prompt:"fixture",wait_ms:1000});
  assert.equal(r.state,"unknown");
  assert.equal(env.startCalls.length,0);
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.equal((await env.driver.observeChat({lane_id:r.lane_id,local_only:true})).state,"unknown");
  const same=await env.driver.sendMessage({lane_id:r.lane_id,model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(same.error,"original_lane_exists");
  assert.equal(env.nativeAttempts.length,1);
});

test("stage2 pinned fallback avoids /me even without a renderer auth atom", async () => {
  const paths=[];
  const env=createMockEnv({electron:true,nativeGuard:()=>"account-a",afterBackendCall:(url)=>paths.push(url),apiMap:{
    "GET /backend-api/conversation/stage2-chat":{status:200,body:stage2Graph()},
  }});
  assert.equal((await env.driver.sendMessage({chat_id:"stage2-chat",expected_account_id:"account-a",model:"fixture-thinking",reasoning_effort:"max",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.deepEqual(paths,["/backend-api/conversation/stage2-chat"]);
  assert.deepEqual(env.nativeAttempts,["account-a"]);
});


test("stage2 concurrent native picker reads coalesce only same scope and in-flight", async () => {
  let time=100000, active="a";
  const paths=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:active,userId:"u"}),nativeGuard:()=>active,
    now:()=>time,preserveOmission:true,afterBackendCall:(url)=>paths.push(url),apiMap:{
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=false":{status:200,body:stage2Catalog},
      "GET /backend-api/models?iim=false&include_icons=false&is_gizmo=true":{status:200,body:stage2Catalog},
    }});
  const r=await Promise.all([
    env.driver.sendMessage({lane_id:"one",prompt:"fixture",wait_ms:1000}),
    env.driver.sendMessage({lane_id:"two",prompt:"fixture",wait_ms:1000}),
    env.driver.sendMessage({lane_id:"three",project_id:"p",prompt:"fixture",wait_ms:1000}),
  ]);
  assert.ok(r.every(x=>x.state==="settled"));
  assert.equal(paths.length,2);
  assert.equal(env.startCalls.length,3);
  time+=5000;
  assert.equal((await env.driver.sendMessage({lane_id:"four",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.equal(paths.length,3,"settled catalog must not be reused");
  active="b";time+=5000;
  assert.equal((await env.driver.status({catalog_only:true})).account.account_id,"b");
  assert.equal(paths.length,4);
});

test("stage2 fallback membership 429 preserves Retry-After without another backend call", async () => {
  const paths=[];
  const env=createMockEnv({electron:true,afterBackendCall:url=>paths.push(url),apiMap:{
    "GET /backend-api/me":{status:200,body:{id:"display"}},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:429,headers:{"retry-after":"17"},body:{error:"limited"}},
  }});
  const first=await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(first.error,"backend_http_429");
  assert.equal(first.retry_after,"17");
  assert.equal(first.executed,false);
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000})).error,"backend_http_429");
  assert.equal((await env.driver.status({account_only:true})).retry_after,"17");
  assert.equal(paths.length,2);
  assert.equal(env.nativeAttempts.length,0);
});


test("short Control wait cannot return a native handle before its admission identity", async () => {
  const env=createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account"}}},
    deferredAdmission:true,
  });
  const result=await env.driver.sendMessage({lane_id:"deferred",prompt:"fixture",wait_ms:0});
  assert.ok(["in_progress","settled"].includes(result.state));
  assert.equal(env.identityUpdates.filter(e=>e.kind==="admission").length,1);
  assert.ok(result.user_message_id && result.parent_message_id);
  assert.equal(env.identityUpdates[1].identity.user_message_id,result.user_message_id);
  assert.equal(env.startCalls.length,1);
});


test("deferred native handle preserves the no-ACK and startup-stop boundaries", async () => {
  for (const cancel of [false,true]) {
    let entered;
    const gate=new Promise(r=>{entered=r});
    const env=createMockEnv({
      apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"account"}}},
      deferredAdmission:true,
      admissionBehavior(event,ack){entered({event,ack});},
    });
    const pending=env.driver.sendMessage({lane_id:"deferred",prompt:"fixture",wait_ms:0});
    const {event,ack}=await gate;
    assert.equal(env.startCalls.length,0);
    if(cancel) await env.driver.stopGeneration({lane_id:event.lane_id});
    const result=await pending;
    assert.equal(result.state,"rejected");
    assert.equal(result.executed,false);
    assert.equal(result.error,cancel?"chatgpt_generation_stopped":"dispatch_admission_timeout");
    assert.equal(ack(),false);
    assert.equal(env.startCalls.length,0);
  }
});

// W4: validate negative evidence at the actual AppHost transport boundary.
test("stage2 unknown scoped membership cannot authorize a native effect", async () => {
  for (const [status,body,code] of [
    [503,{error:"unavailable"},"backend_http_503"],
    [500,{error:"unavailable"},"backend_http_500"],
    [401,{error:"unauthorized"},"backend_http_401"],
    [409,{error:"account_changed"},"backend_http_409"],
    [200,{},"pinned_account_unavailable"],
    [200,{id:"other-user"},"pinned_account_unavailable"],
    [200,{id:"display",account_id:"account-a"},"pinned_account_unavailable"],
    [200,"not JSON","pinned_account_unavailable"],
  ]) {
    const paths=[];
    let active="account-a";
    const env=createMockEnv({electron:true,nativeGuard:()=>active,
      afterBackendCall:(url,opts)=>{
        const pin=opts.headers?.["X-OpenAI-Expected-Account-Id"];
        paths.push([url,pin]);
        if(pin==="account-a")active="account-b";
        if(pin==="account-b")active="account-a";
      },
      apiMap:{
        "GET /backend-api/me":{status:opts=>opts.headers?.["X-OpenAI-Expected-Account-Id"]==="account-b"?status:200,body:opts=>{
          const pin=opts.headers?.["X-OpenAI-Expected-Account-Id"];
          return pin==="account-b"?body:pin?{id:"display",account_id:pin}:{id:"display"};
        }},
        "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{accounts:{"account-a":{account:{}},"account-b":{account:{}}}}},
      }});
    // Set the simulated backend response status separately from the typed
    // host guard; an ordinary 409 body must not impersonate that guard.
    const r=await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000});
    assert.equal(r.error,code,JSON.stringify({status,body,r}));
    assert.equal(r.executed,false);
    assert.equal(env.nativeAttempts.length,0);
    assert.equal(paths.length,4);
  }
});

test("stage2 membership inventory must not silently discard malformed or conflicting candidates", async () => {
  const good={account:{account_id:"a"}};
  for(const body of [
    null, {}, {accounts:[]},
    {accounts:{a:good,b:null}},
    {accounts:{a:good,b:{}}},
    {accounts:{a:good,b:{account:[]}}},
    {accounts:{a:good,b:{account:{account_id:"a"}}}},
    {accounts:{a:good,b:{account:{account_id:""}}}},
    {accounts:{a:good,b:{account:{is_deactivated:"false"}}}},
    {accounts:{a:good,b:{account:{},can_access_with_session:"false"}}},
    {accounts:{a:good},account_ordering:["a","missing"]},
    {accounts:{a:good},account_ordering:["a","a"]},
    {accounts:{a:good},account_ordering:null},
    {accounts:{a:good,default:{account:{account_id:"missing"}}}},
  ]) {
    let scoped=0;
    const env=createMockEnv({electron:true,nativeGuard:()=>"a",apiMap:{
      "GET /backend-api/me":{status:200,body:opts=>{if(opts.headers?.["X-OpenAI-Expected-Account-Id"])scoped++;return {id:"display"};}},
      "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body},
    }});
    const r=await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000});
    assert.equal(r.error,"account_membership_invalid",JSON.stringify(body));
    assert.equal(r.executed,false);
    assert.equal(scoped,0);
    assert.equal(env.nativeAttempts.length,0);
  }
});

test("stage2 valid default alias, explicit native ineligibility and unordered entries are handled without added requests", async () => {
  const paths=[];
  const env=createMockEnv({electron:true,nativeGuard:()=>"a",afterBackendCall:(url,opts)=>paths.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),apiMap:{
    "GET /backend-api/me":{status:200,body:{id:"display"}},
    "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,body:{
      accounts:{default:{account:{account_id:"a"}},a:{account:{account_id:"a"}},b:{account:{}},c:{account:{is_deactivated:true}},d:{account:{},can_access_with_session:false}},
      account_ordering:["a"],
    }},
  }});
  const r=await env.driver.sendMessage({model:"auto",prompt:"fixture",wait_ms:1000});
  assert.equal(r.state,"settled");
  assert.equal(r.account_id,"a");
  assert.equal(env.nativeAttempts.length,1);
  assert.deepEqual(env.guardRejects,[{path:"/me",pin:"b"}]);
  assert.equal(paths.length,3);
});

test("stage2 fallback status retains canonical resolution failure separately from authenticated display identity", async () => {
  for(const [status,retry] of [[503,null],[429,"17"]]) {
    const paths=[];
    const env=createMockEnv({electron:true,afterBackendCall:url=>paths.push(url),apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"display"}},
      "GET /backend-api/accounts/check/v4-2023-04-27":{status,body:{error:"unavailable"},headers:retry?{"retry-after":retry}:{}},
    }});
    const st=await env.driver.status({account_only:true});
    assert.equal(st.state,"ok");
    assert.equal(st.auth_state,"authenticated");
    assert.equal(st.account.id,"display");
    assert.equal(st.account.account_id,null);
    assert.match(st.backend_error,new RegExp("backend_http_"+status));
    assert.equal(st.retry_after??null,retry);
    assert.equal(paths.length,2);
  }
});

test("stage2 catalog failures are distinct from authenticated readiness and valid empty inventory", async () => {
  const modelPath="/backend-api/models?iim=false&include_icons=false&is_gizmo=false";
  for (const [status,body,headers,error] of [
    [503,{error:"catalog unavailable"},{"retry-after":"17"},"backend_http_503"],
    [429,{error:"rate limited"},{"retry-after":"17"},"backend_http_429"],
    [200,{not_models:[]},{},"model_catalog_invalid"],
    [200,{models:[{slug:"valid"},null]},{},"model_catalog_invalid"],
    [200,{models:[{slug:" "}]},{},"model_catalog_invalid"],
    [200,{models:[{slug:"valid"}],error:"unavailable"},{},"model_catalog_invalid"],
    [200,{models:[]},{},null],
  ]) for (const catalogOnly of [false,true]) {
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
      afterBackendCall:(url,opts)=>reads.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"display",account_id:"a"}},
      ["GET "+modelPath]:{status,body,headers},
    }});
    const result=await env.driver.status(catalogOnly?{catalog_only:true}:{});
    assert.equal(result.state,"ok");
    assert.equal(result.auth_state,"authenticated");
    assert.equal(result.ui_state,"ready");
    assert.equal(result.models.length,0);
    if(error) assert.match(result.backend_error,new RegExp(error));
    else assert.equal(result.backend_error,undefined);
    assert.equal(result.retry_after??null,headers["retry-after"]??null);
    assert.deepEqual(reads,catalogOnly?[[modelPath,"a"]]:[["/backend-api/me","a"],[modelPath,"a"]]);
  }
});

test("stage2 invalid model inventory cannot authorize any picker-dependent send", async () => {
  const route="/backend-api/models?iim=false&include_icons=false&is_gizmo=false";
  for (const body of [{...stage2Catalog,error:"inventory unavailable"},{...stage2Catalog,error:{message:"inventory unavailable",code:"catalog_fixture"}},{...stage2Catalog,models:[...stage2Catalog.models,null]}]) {
    for (const opts of [{},{model:"fixture",reasoning_effort:"medium"},{model:"fixture",utility:true,temporary:true}]) {
      const reads=[];
      const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",preserveOmission:true,
        afterBackendCall:url=>reads.push(url),apiMap:{["GET "+route]:{status:200,body,headers:{"retry-after":"17"}}}});
      const result=await env.driver.sendMessage({...opts,prompt:"fixture",wait_ms:1000});
      assert.equal(result.error,"model_catalog_invalid");
      assert.equal(result.executed,false);
      assert.equal(result.retry_after,"17");
      if(body.error) assert.match(result.detail,/inventory unavailable/);
      if(typeof body.error === "object") assert.match(result.detail,/catalog_fixture/);
      assert.equal((await env.driver.sendMessage({model:"fixture-thinking",prompt:"blocked"})).error,"backend_http_429");
      assert.equal(env.nativeAttempts.length,0);
      assert.deepEqual(reads,[route]);
    }
  }
});

test("stage2 default account alias never reaches a native request as a pin", async () => {
  for (const nativeIdentity of [undefined,()=>({id:"default",userId:"display"})]) {
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity,nativeGuard:()=>"a",afterBackendCall:url=>reads.push(url),apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"display",account_id:"default"}},
    }});
    const status=await env.driver.status({account_only:true});
    assert.equal(status.account.account_id,null);
    assert.match(status.backend_error,/pinned_account_unavailable/);
    assert.equal((await env.driver.sendMessage({model:"auto",prompt:"fixture"})).error,"pinned_account_unavailable");
    assert.equal(env.nativeAttempts.length,0);
    const before=reads.length;
    assert.equal((await env.driver.sendMessage({expected_account_id:"default",model:"auto",prompt:"fixture"})).error,"invalid_expected_account_id");
    assert.equal((await env.driver.createProject({expected_account_id:"default",name:"Fixture"})).error,"invalid_expected_account_id");
    assert.equal((await env.driver.listProjects({expected_account_id:"default"})).error,"invalid_expected_account_id");
    assert.equal(reads.length,before);
    assert.equal(env.nativeAttempts.length,0);
  }
  const reads=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"default",userId:"display"}),nativeGuard:()=>"a",afterBackendCall:url=>reads.push(url),apiMap:{
    "GET /backend-api/me":{status:200,body:{id:"display",account_id:"a"}},
  }});
  assert.equal((await env.driver.status({account_only:true})).account.account_id,"a");
  assert.equal((await env.driver.sendMessage({model:"auto",prompt:"fixture"})).state,"settled");
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.deepEqual(reads,["/backend-api/me","/backend-api/me"]);
});

test("stage2 create projects accept native omitted name, reject contradictory identities without replay", async () => {
  for (const [gizmo,ok] of [
    [{id:"new-project"},true],
    [{id:"new-project",display:{name:"  Requested  "}},true],
    [{id:"new-project",display:{name:"Unrelated"}},false],
    [{id:"new-project",display:{name:"Requested"},name:"Unrelated"},false],
    [{id:"new-project",name:"requested"},false],
    [{id:"new-project",name:""},false],
    [{id:" unrelated-project ",name:"Requested"},false],
  ]) {
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",afterBackendCall:(url,opts)=>reads.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),apiMap:{
      "POST /backend-api/projects":{status:200,headers:{"retry-after":"17"},body:opts=>{
        assert.equal(JSON.parse(opts.body).name,"Requested");
        return {resource:{gizmo}};
      }},
    }});
    const result=await env.driver.createProject({name:" Requested ",expected_account_id:"a"});
    assert.equal(result.state,ok?"ok":"error");
    if(ok) { assert.equal(result.project_id,"new-project"); assert.equal(result.name,"Requested"); }
    else { assert.equal(result.creation_outcome,"unknown"); assert.equal(result.error,"project_create_unknown"); }
    assert.equal(result.retry_after,"17");
    assert.deepEqual(reads,[["/backend-api/projects","a"]]);
  }
});


test("stage2 project list and create use Control ID validity and preserve failure deadlines", async () => {
  const list="/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
  for(const id of ["bad/project","bad\\project","bad?project","bad#project",".","..","bad project","bad\u0085project","bad\u0000project","é".repeat(65)]) {
    for(const creation of [false,true]) {
      const reads=[];
      const route=creation?"/backend-api/projects":list;
      const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
        afterBackendCall:url=>reads.push(url),apiMap:{[(creation?"POST ":"GET ")+route]:{status:200,headers:{"retry-after":"17"},body:creation?{resource:{gizmo:{id}}}:{items:[{id,name:"Unrelated"}],cursor:null}}}});
      const result=creation?await env.driver.createProject({name:"Requested"}):await env.driver.listProjects();
      assert.equal(result.error,creation?"project_create_unknown":"project_list_invalid");
      if(creation) assert.equal(result.creation_outcome,"unknown");
      assert.equal(result.retry_after,"17");
      assert.equal((await env.driver.sendMessage({model:"fixture-thinking",prompt:"blocked"})).error,"backend_http_429");
      assert.equal(env.nativeAttempts.length,0);
      assert.deepEqual(reads,[route]);
    }
  }
  const id="é".repeat(64);
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",apiMap:{
    ["GET "+list]:{status:200,body:{items:[{id,name:"Allowed"}],cursor:null}},
    "POST /backend-api/projects":{status:200,body:{resource:{gizmo:{id}}}},
  }});
  assert.equal((await env.driver.listProjects()).projects[0].id,id);
  assert.equal((await env.driver.createProject({name:"Allowed"})).project_id,id);
});

test("stage2 semantic creation error shares actual cooldown without inventing one", async () => {
  for(const retry of ["17","invalid-retry-after",null]) {
    const reads=[];
    let now=100000;
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",now:()=>now,
      afterBackendCall:url=>reads.push(url),apiMap:{"POST /backend-api/projects":{status:200,body:{error:retry===null?{message:"creation uncertain",code:"create_fixture"}:"creation uncertain"},headers:retry?{"retry-after":retry}:{}}}});
    const result=await env.driver.createProject({name:"Requested"});
    assert.equal(result.creation_outcome,"unknown");
    assert.equal(result.retry_after??null,retry);
    assert.match(result.detail,/creation uncertain/);
    if(retry===null) assert.match(result.detail,/create_fixture/);
    const send=()=>env.driver.sendMessage({model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
    if(retry==="17") {
      assert.equal((await send()).error,"backend_http_429");
      assert.equal(env.nativeAttempts.length,0);
      now+=17000;
    }
    assert.equal((await send()).state,"settled");
    assert.equal(env.nativeAttempts.length,1);
    assert.deepEqual(reads,["/backend-api/projects"]);
  }
});

test("stage2 semantic account failure is never authentication or admission evidence", async () => {
  const me="/backend-api/me", memberships="/backend-api/accounts/check/v4-2023-04-27";
  for (const fault of ["direct","membership","scoped"]) for (const retry of [null,"17","invalid-retry-after"]) {
    const error=retry===null?"identity unavailable":{message:"identity unavailable",code:"fixture_identity"};
    const detail=typeof error==="string"?error:JSON.stringify(error);
    const headers=retry?{"retry-after":retry}:{};
    const pin=opts=>opts.headers?.["X-OpenAI-Expected-Account-Id"];
    const apiMap={
      ["GET "+me]:{status:200,headers:opts=>fault==="direct"||fault==="scoped"&&pin(opts)?headers:{},
        body:opts=>fault==="direct"?{id:"display",account_id:"a",error}:
          pin(opts)?{id:"display",account_id:"a",...(fault==="scoped"?{error}:{})}:{id:"display"}},
      ["GET "+memberships]:{status:200,headers:fault==="membership"?headers:{},
        body:{accounts:{a:{account:{account_id:"a"}}},...(fault==="membership"?{error}:{})}},
    };
    const expected=fault==="direct"?[[me,null]]:fault==="membership"?[[me,null],[memberships,null]]:
      [[me,null],[memberships,null],[me,"a"]];
    for (const status of [false,true]) {
      const reads=[];
      const env=createMockEnv({electron:true,nativeGuard:()=>"a",afterBackendCall:(url,opts)=>reads.push([url,pin(opts)??null]),apiMap});
      const result=status?await env.driver.status({account_only:true}):
        await env.driver.sendMessage({model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
      if(status) {
        assert.equal(result.auth_state,fault==="direct"?"loading":"authenticated");
        assert.equal(result.account?.account_id??null,null);
        assert.equal(result.account?.id??null,fault==="direct"?null:"display");
        assert.match(result.backend_error,/backend_semantic_error: /);
        assert.ok(result.backend_error.endsWith(detail));
        assert.equal(result.ui_state,"ready");
      } else {
        assert.equal(result.error,"backend_semantic_error");
        assert.equal(result.detail,detail);
        assert.equal(result.executed,false);
      }
      assert.equal(result.retry_after??null,retry);
      assert.deepEqual(reads,expected);
      assert.equal(env.nativeAttempts.length,0);
    }
  }
  // A successful scoped read with a null error is valid, even with a header.
  const reads=[];
  const env=createMockEnv({electron:true,nativeGuard:()=>"a",afterBackendCall:url=>reads.push(url),apiMap:{
    ["GET "+me]:{status:200,headers:opts=>pinFor(opts)?{"retry-after":"17"}:{},
      body:opts=>pinFor(opts)?{id:"display",account_id:"a",error:null}:{id:"display",error:null}},
    ["GET "+memberships]:{status:200,body:{accounts:{a:{account:{account_id:"a"}}},error:null}},
  }});
  function pinFor(opts) {return opts.headers?.["X-OpenAI-Expected-Account-Id"];}
  assert.equal((await env.driver.sendMessage({model:"fixture-thinking",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.deepEqual(reads,[me,memberships,me]);
});

test("stage2 native authentication survives failed full metadata without using its fields", async () => {
  const reads=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"native-user"}),nativeGuard:()=>"a",
    afterBackendCall:url=>reads.push(url),apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"not-evidence",account_id:"other",name:"unproved",error:{message:"metadata unavailable",code:"fixture_metadata"}}},
    }});
  const full=await env.driver.status();
  assert.equal(full.auth_state,"authenticated");
  assert.equal(full.ui_state,"ready");
  assert.equal(full.account.id,"native-user");
  assert.equal(full.account.account_id,"a");
  assert.equal(full.account.name,null);
  assert.equal(full.models.length,0);
  assert.match(full.backend_error,/metadata unavailable.*fixture_metadata/);
  const local=await env.driver.status({account_only:true});
  assert.equal(local.account.account_id,"a");
  assert.equal(local.backend_error,undefined);
  assert.equal((await env.driver.sendMessage({model:"fixture-thinking",prompt:"fixture",wait_ms:1000})).state,"settled");
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.deepEqual(reads,["/backend-api/me"]);
});

test("stage2 semantic graph and stream-status failure cannot prove send, read or recovery", async () => {
  const path="/backend-api/conversation/chat";
  const graph={conversation_id:"chat",current_node:"answer",mapping:{
    root:{parent:null,message:null},
    user:{parent:"root",message:{id:"user",author:{role:"user"},content:{content_type:"text",parts:["fixture"]}}},
    answer:{parent:"user",message:{id:"answer",author:{role:"assistant"},recipient:"all",channel:"final",end_turn:true,
      status:"finished_successfully",content:{content_type:"text",parts:["unproved answer"]}}}
  }};
  for (const electron of [false,true]) for (const mode of ["send","read","ready","cold","stream-ready","stream-cold"]) {
    const stream=mode.startsWith("stream-"), reads=[];
    const error={message:"graph evidence unavailable",code:"fixture_graph"};
    const headers={"retry-after":"17"};
    const env=createMockEnv({electron,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
      afterBackendCall:url=>reads.push(url),apiMap:{
        "GET /backend-api/me":{status:200,body:{id:"display",account_id:"a"}},
        ["GET "+path]:{status:200,headers:stream?{}:headers,body:{...graph,...(stream?{}:{error})}},
        ["GET "+path+"/stream_status"]:{status:200,headers:stream?headers:{},body:{status:"IDLE",...(stream?{error}:{})}},
      }});
    const origin={lane_id:"original",chat_id:"chat",account_id:"a",project_id:null,user_message_id:"user",parent_message_id:"root"};
    let result;
    if(mode==="send") result=await env.driver.sendMessage({chat_id:"chat",expected_account_id:"a",model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
    else if(mode==="read") result=await env.driver.readChat({chat_id:"chat",expected_account_id:"a"});
    else result=await env.driver.observeChat(mode.endsWith("cold")?origin:{chat_id:"chat",account_id:"a"});
    assert.equal(result.state,mode==="send"?"rejected":mode==="read"?"error":"unknown");
    assert.equal(result.error,"backend_semantic_error");
    assert.equal(result.detail,JSON.stringify(error));
    assert.equal(result.retry_after,"17");
    assert.equal(result.assistant_text??"","");
    assert.equal(result.remote_head,undefined);
    if(mode==="send") assert.equal(result.executed,false);
    assert.equal(env.nativeAttempts.length,0);
    assert.deepEqual(reads,[...(electron?[]:["/backend-api/me"]),...(mode==="send"||mode==="read"?[path]:
      stream?[path+"/stream_status"]:[path+"/stream_status",path])]);
  }
});

test("stage2 concurrent semantic graph readers share one actual deadline, not a retry", async () => {
  let now=100000;
  const reads=[], path="/backend-api/conversation/chat";
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
    now:()=>now,afterBackendCall:url=>reads.push(url),apiMap:{
      ["GET "+path]:{status:200,headers:{"retry-after":"17"},body:{error:"graph unavailable"}},
    }});
  const results=await Promise.all([1,2,3].map(()=>env.driver.readChat({chat_id:"chat",expected_account_id:"a"})));
  for(const result of results) {
    assert.equal(result.error,"backend_semantic_error");
    assert.equal(result.detail,"graph unavailable");
    assert.equal(result.retry_after,"17");
  }
  const send=lane_id=>env.driver.sendMessage({lane_id,model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
  const blocked=await Promise.all(["one","two","three"].map(send));
  assert.ok(blocked.every(r=>r.error==="backend_http_429"&&r.retry_after==="17"&&r.executed===false));
  now+=16999;
  const last=await send("last-blocked");
  assert.equal(last.error,"backend_http_429");
  assert.equal(last.retry_after,"1");
  assert.equal(env.nativeAttempts.length,0);
  now++;
  assert.equal((await send("at-expiry")).state,"settled");
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.deepEqual(reads,[path]);
});

test("stage2 populated project error preserves list refusal and possible create outcome", async () => {
  const error={message:"project evidence unavailable",code:"fixture_project"};
  for(const create of [false,true]) {
    const path=create?"/backend-api/projects":"/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50";
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
      afterBackendCall:url=>reads.push(url),apiMap:{[(create?"POST ":"GET ")+path]:{
        status:200,headers:{"retry-after":"17"},
        body:create?{resource:{gizmo:{id:"valid-id",name:"Requested"}},error}:{items:[{id:"valid-id",name:"Requested"}],cursor:null,error},
      }}});
    const result=create?await env.driver.createProject({name:"Requested"}):await env.driver.listProjects();
    assert.equal(result.state,"error");
    assert.equal(result.error,create?"project_create_unknown":"project_list_invalid");
    assert.equal(result.detail,JSON.stringify(error));
    assert.equal(result.retry_after,"17");
    assert.equal(result.creation_outcome,create?"unknown":undefined);
    assert.equal(result.projects,undefined);
    assert.equal(result.project_id,undefined);
    assert.deepEqual(reads,[path]);
  }
});

test("stage2 recovered tracked unknown replaces the complete error projection", async () => {
  const path="/backend-api/conversation/recovered/stream_status";
  const error={code:"fixture_new_observation",message:"new observation denied"};
  for (const scenario of ["headerless","new-header","no-detail","native-guard"]) {
    let now=100000, tokenAccount="a", guardPhase=true;
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),
      nativeGuard:()=>tokenAccount,now:()=>now,afterBackendCall:url=>reads.push(url),
      completionBehavior(a) {
        a.onEarlyStreamHandoff("recovered");
        a.onError({responseStatus:429,message:"original stream throttle",retry_after:"17"});
        return {streamRequestId:"original-stream"};
      },
      apiMap:{["GET "+path]:{status:200,
        headers:scenario==="new-header"?{"retry-after":"7"}:{},
        body:()=>scenario==="no-detail" || (scenario==="native-guard" && !guardPhase)
          ? {status:"FUTURE_STATUS"} : {status:"IDLE",error}}}});
    const sent=await env.driver.sendMessage({lane_id:"tracked",model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
    assert.equal(sent.state,"unknown");
    assert.equal(sent.error,"backend_http_429");
    assert.equal(sent.detail,"original stream throttle");
    assert.equal(sent.retry_after,"17");
    assert.ok(sent.user_message_id && sent.parent_message_id);
    const origin={lane_id:sent.lane_id,chat_id:sent.chat_id,account_id:sent.account_id,
      project_id:sent.project_id,user_message_id:sent.user_message_id,parent_message_id:sent.parent_message_id};
    assert.equal(JSON.stringify(await env.driver.observeChat({...origin,local_only:true})),JSON.stringify(sent));
    now+=16999;
    const active=await env.driver.observeChat(origin);
    assert.equal(active.error,"backend_http_429");
    assert.equal(active.detail,"Retry-After cooldown");
    assert.equal(active.retry_after,"1");
    assert.equal(reads.length,0);
    now++;
    if(scenario==="native-guard") tokenAccount="b";
    const obs=await env.driver.observeChat(origin);
    assert.equal(obs.state,"unknown");
    for(const [key,value] of Object.entries(origin)) assert.equal(obs[key],value,key);
    assert.equal(obs.error,scenario==="no-detail"?"stream_status_unknown":scenario==="native-guard"?"backend_http_409":"backend_semantic_error");
    assert.equal(obs.detail,scenario==="no-detail"?undefined:scenario==="native-guard"?"account_changed":JSON.stringify(error));
    assert.equal(obs.native_error_code,scenario==="native-guard"?"account_changed":undefined);
    assert.equal(obs.retry_after,scenario==="new-header"?"7":undefined);
    assert.equal(obs.remote_head,undefined);
    assert.equal(obs.assistant_text,"");
    assert.equal((await env.driver.status({account_only:true})).retry_after,scenario==="new-header"?"7":undefined);
    if(scenario==="native-guard") {
      assert.deepEqual(env.guardRejects,[{path:"/conversation/recovered/stream_status",pin:"a"}]);
      tokenAccount="a"; guardPhase=false;
      const next=await env.driver.observeChat(origin);
      assert.equal(next.error,"stream_status_unknown");
      for(const key of ["detail","native_error_code","retry_after"]) assert.equal(next[key],undefined,key);
    }
    assert.deepEqual(reads,[path]);
    assert.deepEqual(env.nativeAttempts,["a"]);
    assert.equal(env.startCalls.length,1);
    assert.equal(JSON.stringify(await env.driver.observeChat({...origin,local_only:true})),JSON.stringify(sent));
  }
  for(const header of [undefined,"7"]) {
    const reads=[];
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),
      nativeGuard:()=>"a",afterBackendCall:url=>reads.push(url),
      apiMap:{["GET "+path]:{status:200,headers:header?{"retry-after":header}:{},body:{status:"IDLE",error}}}});
    const origin={lane_id:"cold",chat_id:"recovered",account_id:"a",project_id:null,user_message_id:"user",parent_message_id:"root"};
    const obs=await env.driver.observeChat(origin);
    assert.equal(obs.state,"unknown");
    assert.equal(obs.error,"backend_semantic_error");
    assert.equal(obs.detail,JSON.stringify(error));
    assert.equal(obs.retry_after,header);
    assert.equal(obs.native_error_code,undefined);
    assert.equal(obs.assistant_text,undefined);
    assert.equal(obs.remote_head,undefined);
    assert.equal(obs.lane_id,"cold");
    assert.equal(obs.chat_id,"recovered");
    assert.deepEqual(reads,[path]);
    assert.equal(env.nativeAttempts.length,0);
  }
});

test("stage2 malformed membership uses only its current header and exact deadline", async () => {
  const me="/backend-api/me", check="/backend-api/accounts/check/v4-2023-04-27";
  for (const header of ["17",new Date(117000).toUTCString(),undefined,"invalid-retry-after"]) {
    let now=100000;
    const reads=[];
    const env=createMockEnv({electron:true,now:()=>now,afterBackendCall:url=>reads.push(url),apiMap:{
      ["GET "+me]:{status:200,headers:{"retry-after":"99"},body:{id:"display"}},
      ["GET "+check]:{status:200,headers:header?{"retry-after":header}:{},body:{accounts:[]}},
    }});
    const send=()=>env.driver.sendMessage({model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
    const first=await send();
    assert.equal(first.state,"rejected");
    assert.equal(first.executed,false);
    assert.equal(first.error,"account_membership_invalid");
    assert.equal(first.detail,"native membership inventory is incomplete or inconsistent");
    assert.equal(first.retry_after,header);
    assert.deepEqual(reads,[me,check]);
    now+=16999;
    const before=await send();
    const valid=header=== "17" || header===new Date(117000).toUTCString();
    assert.equal(before.error,valid?"backend_http_429":"account_membership_invalid");
    assert.equal(before.retry_after,valid?"1":header);
    assert.equal(reads.length,valid?2:4);
    now++;
    const expired=await send();
    assert.equal(expired.error,"account_membership_invalid");
    assert.equal(expired.retry_after,header);
    assert.equal(reads.length,valid?4:6);
    assert.equal(env.nativeAttempts.length,0);
  }
});

test("stage2 account rejection never borrows a valid display header or arms a local mismatch", async () => {
  const me="/backend-api/me", check="/backend-api/accounts/check/v4-2023-04-27";
  for (const scenario of ["ambiguous","empty","membership","scoped","alias","local-pin"]) {
    for (const status of [false,true]) {
      if (status && scenario==="local-pin") continue;
      const reads=[];
      const pin=opts=>opts.headers?.["X-OpenAI-Expected-Account-Id"];
      const env=createMockEnv({electron:scenario!=="local-pin",afterBackendCall:url=>reads.push(url),apiMap:{
        ["GET "+me]:{status:200,headers:opts=>pin(opts)?(scenario==="scoped"?{"retry-after":"7"}:{}):{"retry-after":"17"},
          body:opts=>pin(opts)?{id:scenario==="scoped"?"wrong":"display",account_id:pin(opts)}:
            {id:"display",...(scenario==="alias"?{account_id:"default"}:scenario==="local-pin"?{account_id:"a"}:{})}},
        ["GET "+check]:{status:200,body:{accounts:scenario==="membership"?[]:scenario==="empty"?{}:
          scenario==="ambiguous"?{a:{account:{}},b:{account:{}}}:{a:{account:{}}}}},
      }});
      const result=status?await env.driver.status({account_only:true}):await env.driver.sendMessage({
        ...(scenario==="local-pin"?{expected_account_id:"b"}:{}),model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
      const code=scenario==="membership"?"account_membership_invalid":scenario==="local-pin"?"pinned_account_mismatch":"pinned_account_unavailable";
      if(status) {
        assert.match(result.backend_error,new RegExp("^"+code+":"));
        assert.equal(result.account.account_id,null);
      } else {
        assert.equal(result.state,"rejected");
        assert.equal(result.error,code);
        assert.equal(result.executed,false);
      }
      assert.equal(result.retry_after,scenario==="scoped"?"7":scenario==="alias"?"17":undefined,scenario);
      assert.equal(env.nativeAttempts.length,0);
    }
  }
});

test("stage2 malformed graph shapes propagate actual headers but valid local mismatches do not", async () => {
  const graphPath="/backend-api/conversation/chat";
  for (const scenario of ["missing-node","missing-mapping","ready-missing-mapping","expected-head","expected-project","busy","future"]) {
    const reads=[];
    const env=createMockEnv({electron:true,now:()=>100000,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
      afterBackendCall:url=>reads.push(url),apiMap:{
        ["GET "+graphPath]:{status:200,headers:{"retry-after":"17"},body:{conversation_id:"chat",gizmo_id:"other-project",
          ...(scenario==="missing-node"?{}:{current_node:"head"}),mapping:["missing-mapping","ready-missing-mapping"].includes(scenario)?{}:
          {head:{parent:null,message:{status:scenario==="busy"?"in_progress":"finished_successfully",author:{role:"assistant"}}}}}},
        ["GET "+graphPath+"/stream_status"]:{status:200,headers:{"retry-after":"17"},body:{status:scenario==="future"?"FUTURE":"IDLE"}},
      }});
    const result=["ready-missing-mapping","future"].includes(scenario)?await env.driver.observeChat({chat_id:"chat",account_id:"a"}):
      await env.driver.sendMessage({chat_id:"chat",expected_account_id:"a",model:"fixture-thinking",prompt:"fixture",wait_ms:1000,
        ...(scenario==="expected-head"?{expected_head:"old"}:scenario==="expected-project"?{project_id:"project"}:{})});
    const shape=["missing-node","missing-mapping","ready-missing-mapping"].includes(scenario);
    const expected={"expected-head":"expected_head_mismatch","expected-project":"pinned_project_mismatch",busy:"generation_already_active",future:"stream_status_unknown"};
    assert.equal(result.error,expected[scenario]||"remote_head_unavailable",scenario);
    assert.equal(result.retry_after,shape?"17":undefined,scenario);
    assert.equal((await env.driver.status({account_only:true})).retry_after,shape?"17":undefined,scenario);
    if (["ready-missing-mapping","future"].includes(scenario)) assert.equal(result.detail,undefined);
    assert.deepEqual(reads,["ready-missing-mapping","future"].includes(scenario)?
      [graphPath+"/stream_status",...(scenario==="future"?[]:[graphPath])]:[graphPath]);
    assert.equal(env.nativeAttempts.length,0);
  }
});

test("stage2 shared malformed graph has one response deadline and no native start before expiry", async () => {
  let now=100000;
  const path="/backend-api/conversation/chat", reads=[];
  const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
    now:()=>now,afterBackendCall:url=>reads.push(url),apiMap:{
      ["GET "+path+"/stream_status"]:{status:200,body:{status:"IDLE"}},
      ["GET "+path]:{status:200,headers:{"retry-after":"17"},body:{current_node:"missing",mapping:{}}},
    }});
  const results=await Promise.all([1,2].map(()=>env.driver.observeChat({chat_id:"chat",account_id:"a"})));
  for(const result of results) {
    assert.equal(result.state,"unknown");
    assert.equal(result.error,"remote_head_unavailable");
    assert.equal(result.retry_after,"17");
    assert.equal(result.detail,undefined);
  }
  assert.equal(reads.filter(url=>url===path).length,1);
  assert.equal(reads.filter(url=>url===path+"/stream_status").length,2);
  now+=16999;
  const send=()=>env.driver.sendMessage({expected_account_id:"a",model:"fixture-thinking",prompt:"fixture",wait_ms:1000});
  const blocked=await send();
  assert.equal(blocked.error,"backend_http_429");
  assert.equal(blocked.retry_after,"1");
  assert.equal(blocked.executed,false);
  assert.equal(env.nativeAttempts.length,0);
  now++;
  assert.equal((await send()).state,"settled");
  assert.deepEqual(env.nativeAttempts,["a"]);
  assert.equal(reads.length,3);
});

test("stage2 Retry-After accepts only delay-seconds or calendar-valid HTTP dates", async () => {
  const epoch=Date.UTC(2026,11,3);
  const me="/backend-api/me", check="/backend-api/accounts/check/v4-2023-04-27";
  const obsolete = ms => {
    const date=new Date(ms);
    const weekday=["Sunday","Monday","Tuesday","Wednesday","Thursday","Friday","Saturday"][date.getUTCDay()];
    const [,day,month,year,time]=date.toUTCString().split(" ");
    return weekday+", "+day+"-"+month+"-"+year.slice(-2)+" "+time+" GMT";
  };
  const valid=[
    ["17",17],["00017",17],["0",0],
    ["Thu, 03 Dec 2026 00:00:17 GMT",17],
    ["Thursday, 03-Dec-26 00:00:17 GMT",17],
    ["Thu Dec  3 00:00:17 2026",17],
    ["Wed, 02 Dec 2026 23:59:59 GMT",0],
    ["Tue, 29 Feb 2028 00:00:00 GMT",17,Date.UTC(2028,1,29)-17000],
    ["Thu Dec 10 00:00:17 2026",17,Date.UTC(2026,11,10)],
    ["Friday, 01-Jan-00 00:00:00 GMT",17,Date.UTC(2100,0,1)-17000],
    [obsolete(Date.UTC(1977,0,1)),0],
    [obsolete(Date.UTC(2076,11,3)),(Date.UTC(2076,11,3)-epoch)/1000],
    [obsolete(Date.UTC(1976,11,3,0,0,1)),0],
    ["Sat, 31 Dec 2016 23:59:60 GMT",17,Date.UTC(2017,0,1)-17000],
  ];
  const invalid=[
    undefined,"2099-01-01","2099-01-01T00:00:00Z","17.0","+17","-17","1e2",
    "Thu, 3 Dec 2026 00:00:17 GMT","Thu, 03 Dec 2026 00:00:17 UTC",
    "thu, 03 Dec 2026 00:00:17 GMT","Wed, 03 Dec 2026 00:00:17 GMT",
    "Thu, 03 Dec 2026 24:00:00 GMT","Thu, 03 Dec 2026 00:60:00 GMT",
    "Thu, 03 Dec 2026 00:00:60 GMT","Thu, 03 Dec 2026 23:59:61 GMT",
    "Mon, 31 Feb 2099 00:00:00 GMT","Mon, 29 Feb 2100 00:00:00 GMT",
    "Thu, 00 Dec 2026 00:00:17 GMT","Thu, 03 Xxx 2026 00:00:17 GMT",
    "Thu, 03  Dec 2026 00:00:17 GMT","Thu Dec 3 00:00:17 2026",
    "Thurs, 03-Dec-26 00:00:17 GMT","Thursday, 03-Dec-26 00:00:17 UTC",
    "Thursday, 03-Dec-26 00:00:17 GMT, 17",
  ];
  for(const status of [200,429]) {
    for(const [header,seconds,initial=epoch,isValid=true] of [
      ...valid, ...invalid.map(header=>[header,status===429?60:0,epoch,false]),
    ]) {
      let now=initial, active=null;
      const reads=[], label=JSON.stringify({status,header,initial});
      const env=createMockEnv({electron:true,now:()=>now,nativeIdentity:()=>active,
        nativeGuard:()=>active?.id,afterBackendCall:url=>reads.push(url),apiMap:{
          ["GET "+me]:{status:200,body:{id:"display"}},
          ["GET "+check]:{status,headers:header===undefined?{}:{"retry-after":header},body:{accounts:[]}},
        }});
      const first=await env.driver.sendMessage({model:"fixture-thinking",prompt:"bad membership",wait_ms:1000});
      assert.equal(first.state,"rejected",label);
      assert.equal(first.executed,false,label);
      assert.equal(first.error,status===429?"backend_http_429":"account_membership_invalid",label);
      assert.equal(first.retry_after,status===429&&!isValid?"60":header,label);
      assert.deepEqual(reads,[me,check],label);
      assert.equal(env.nativeAttempts.length,0,label);
      active={id:"healthy-account",userId:"display"};
      const send=()=>env.driver.sendMessage({expected_account_id:active.id,model:"fixture-thinking",prompt:"unrelated healthy",wait_ms:1000});
      assert.equal((await env.driver.status({account_only:true})).retry_after,seconds?String(seconds):undefined,label);
      if(seconds) {
        for(const offset of [0,seconds*1000-1]) {
          now=initial+offset;
          const blocked=await send();
          assert.equal(blocked.state,"rejected",label);
          assert.equal(blocked.executed,false,label);
          assert.equal(blocked.error,"backend_http_429",label);
          assert.equal(blocked.retry_after,offset?"1":String(seconds),label);
          assert.equal(env.nativeAttempts.length,0,label);
          assert.equal(env.startCalls.length,0,label);
        }
        now=initial+seconds*1000;
      }
      assert.equal((await send()).state,"settled",label);
      assert.deepEqual(env.nativeAttempts,["healthy-account"],label);
      assert.equal(env.startCalls.length,1,label);
      assert.deepEqual(reads,[me,check],label);
    }
  }
});

test("stage2 selected head shape failure precedes local head and project mismatches", async () => {
  const path="/backend-api/conversation/chat";
  for(const mismatch of [{expected_head:"old"},{project_id:"old"},{expected_head:"old",project_id:"old"}]) {
    for(const mapped of [false,true]) {
      for(const header of ["17",undefined,"2099-01-01"]) {
        let now=Date.UTC(2026,11,3);
        const reads=[], label=JSON.stringify({mismatch,mapped,header});
        const env=createMockEnv({electron:true,now:()=>now,
          nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
          afterBackendCall:url=>reads.push(url),apiMap:{
            ["GET "+path]:{status:200,headers:header?{"retry-after":header}:{},body:{
              conversation_id:"chat",current_node:"head",gizmo_id:"other",
              mapping:mapped?{head:{parent:null,message:{author:{role:"assistant"},status:"finished_successfully"}}}:{},
            }},
          }});
        const send=()=>env.driver.sendMessage({chat_id:"chat",expected_account_id:"a",model:"fixture-thinking",prompt:"fixture",wait_ms:1000,...mismatch});
        const shapeError="remote_head_unavailable";
        const expected=mapped?(mismatch.expected_head?"expected_head_mismatch":"pinned_project_mismatch"):shapeError;
        const first=await send();
        assert.equal(first.state,"rejected",label);
        assert.equal(first.executed,false,label);
        assert.equal(first.error,expected,label);
        assert.equal(first.retry_after,mapped?undefined:header,label);
        if(!mapped) assert.equal(first.detail,"selected conversation head is absent from its graph",label);
        const deadline=!mapped&&header==="17";
        assert.equal((await env.driver.status({account_only:true})).retry_after,deadline?"17":undefined,label);
        now+=16999;
        const before=await send();
        assert.equal(before.state,"rejected",label);
        assert.equal(before.executed,false,label);
        assert.equal(before.error,deadline?"backend_http_429":expected,label);
        assert.equal(before.retry_after,deadline?"1":mapped?undefined:header,label);
        assert.equal(reads.length,deadline?1:2,label);
        now++;
        const boundary=await send();
        assert.equal(boundary.state,"rejected",label);
        assert.equal(boundary.executed,false,label);
        assert.equal(boundary.error,expected,label);
        assert.equal(boundary.retry_after,mapped?undefined:header,label);
        assert.deepEqual(reads,Array(deadline?2:3).fill(path),label);
        assert.equal(env.nativeAttempts.length,0,label);
        assert.equal(env.startCalls.length,0,label);
      }
    }
  }
});

test("stage2 send and readiness require own mapped graph records, not inherited or scalar values", async () => {
  const path="/backend-api/conversation/chat";
  const root={parent:null,message:null};
  const cases=[
    ...["constructor","toString","__proto__"].map(key=>[key,{},false]),
    ...[null,false,true,0,1,"node",[],[root]].map(value=>["head",{head:value},false]),
    ...[null,false,"node",[],[root]].map(mapping=>["0",mapping,false]),
    ...["constructor","toString","__proto__","head"].map(key=>[key,{[key]:root},true]),
  ];
  for (const [current_node,mapping,valid] of cases) {
    for (const mode of ["send","mismatch","observe"]) {
      let now=100000;
      const reads=[], label=JSON.stringify({current_node,mapping,mode});
      const env=createMockEnv({electron:true,now:()=>now,
        nativeIdentity:()=>({id:"a",userId:"display"}),nativeGuard:()=>"a",
        afterBackendCall:url=>reads.push(url),apiMap:{
          ["GET "+path]:{status:200,headers:{"retry-after":"17"},body:{conversation_id:"chat",current_node,mapping}},
          ["GET "+path+"/stream_status"]:{status:200,body:{status:"IDLE"}},
        }});
      const invoke=()=>mode==="observe"?env.driver.observeChat({chat_id:"chat",account_id:"a"}):
        env.driver.sendMessage({chat_id:"chat",expected_account_id:"a",model:"fixture-thinking",prompt:"fixture",wait_ms:1000,
          ...(mode==="mismatch"?{expected_head:"old",project_id:"other"}:{})});
      const result=await invoke();
      const graphReads=()=>reads.filter(url=>url===path).length;
      assert.equal(graphReads(),1,label);
      if (valid) {
        assert.equal(result.state,mode==="observe"?"ready":mode==="send"?"settled":"rejected",label);
        assert.equal(result.error,mode==="mismatch"?"expected_head_mismatch":undefined,label);
        assert.equal(result.retry_after,undefined,label);
        assert.equal((await env.driver.status({account_only:true})).retry_after,undefined,label);
        assert.equal(env.startCalls.length,mode==="send"?1:0,label);
        if(mode==="send") {
          assert.equal(env.startCalls[0].request.parent_message_id,current_node,label);
          assert.equal(env.identityUpdates.find(event=>event.kind==="admission")?.identity?.parent_message_id,current_node,label);
        }
        continue;
      }
      assert.equal(result.state,mode==="observe"?"unknown":"rejected",label);
      if(mode!=="observe") assert.equal(result.executed,false,label);
      assert.equal(result.error,"remote_head_unavailable",label);
      assert.equal(result.detail,mode==="observe"?undefined:"selected conversation head is absent from its graph",label);
      assert.equal(result.retry_after,"17",label);
      now+=16999;
      assert.equal((await invoke()).error,"backend_http_429",label);
      assert.equal(graphReads(),1,label);
      now++;
      assert.equal((await invoke()).error,"remote_head_unavailable",label);
      assert.equal(graphReads(),2,label);
      assert.equal(env.nativeAttempts.length,0,label);
      assert.equal(env.startCalls.length,0,label);
      assert.equal(env.identityUpdates.some(event=>event.kind==="admission"),false,label);
    }
  }
});

// AppHost recovery classifies a final assistant result independently of a
// completed tool error earlier in the exact turn (native recovery A in
// 49792.2797e14fe9.js). An error result is not unfinished execution, but
// only an explicit subsequent terminal can resolve it. No inference from
// stream idleness, elapsed time, visibility or a later user anchor.
test("completed tool error does not poison a later explicit original terminal", async () => {
  const msg = (id, role, channel, status, end_turn, metadata = {}) => ({
    id, author: {role}, channel, status, end_turn, metadata,
    content: {content_type: "text", parts: [id]},
  });
  const complete = "finished_successfully";
  const partial = msg("partial-report", "assistant", "final", complete, false);
  const progress = msg("progress", "assistant", "commentary", complete, false);
  const toolError = msg("tool-error", "tool", "commentary", complete, false, {is_error: true});
  const final = msg("answer", "assistant", "final", complete, true);
  const hidden = msg("bookkeeping", "tool", null, complete, false, {is_visually_hidden_from_conversation: true});
  const stopped = msg("stopped", "assistant", "final", "finished_partial_completion", true,
    {finish_details: {type: "interrupted", reason: "client_stopped"}});
  const cases = [
    ["success", [partial, progress, toolError, final, hidden], "done", "settled", "settled"],
    ["stopped", [progress, toolError, stopped], "done", "stopped", "stopped"],
    ["stopped-success-shape", [progress, toolError, {...stopped,status:complete}], "done", "stopped", "stopped"],
    ["absent-channel", [progress, toolError, {...final, channel:undefined}], "done", "settled", "settled"],
    ["default-recipient", [progress, toolError, {...final, recipient:null}], "done", "settled", "settled"],
    ["empty-final", [progress, toolError, {...final,content:{content_type:"text",parts:[]}}], "done", "settled", "settled", ""],
    ["unavailable-final", [progress, toolError, {...final,content:{content_type:"multimodal_text",parts:[]}}], "eof", "unknown", "settled", ""],
    ["unavailable-live", [progress, toolError, {...final,content:undefined}], "done", "settled", "settled", ""],
    ["analysis-terminal", [progress, toolError, {...final,channel:"analysis"}], "done", "settled", "unknown"],
    ["tool-recipient-terminal", [progress, toolError, {...final,recipient:"tool"}], "done", "settled", "unknown"],
    ["empty-recipient-terminal", [progress, toolError, {...final,recipient:""}], "done", "settled", "unknown"],
    ["commentary-terminal", [progress, toolError, {...final,channel:"commentary"}], "done", "settled", "unknown"],
    ["hidden-terminal", [progress, toolError, {...final,metadata:{is_visually_hidden_from_conversation:true}}], "done", "settled", "unknown"],
    ["hidden-reasoning-terminal", [progress, toolError, {...final,metadata:{is_visually_hidden_reasoning_group:true}}], "done", "settled", "unknown"],
    ["client-only-terminal", [progress, toolError, {...final,metadata:{clientOnlyMessage:{}}}], "done", "settled", "unknown"],
    ["feedback-terminal", [progress, toolError, {...final,metadata:{post_response_feedback:{}}}], "done", "settled", "unknown"],
    ["skip-completion-terminal", [progress, toolError, {...final,content:{content_type:"text",parts:[":: SKIP_","COMPLETION ::"]}}], "done", "settled", "unknown"],
    ["skip-notification-terminal", [progress, toolError, {...final,content:{content_type:"text",text:"skip_notification"}}], "done", "settled", "unknown"],
    ["skip-notification-json-terminal", [progress, toolError, {...final,content:{content_type:"text",parts:['{"type":"skip_notification"}']}}], "done", "settled", "unknown"],
    ["thoughts-terminal", [progress, toolError, {...final,content:{content_type:"thoughts",parts:[]}}], "done", "settled", "unknown"],
    ["recap-terminal", [progress, toolError, {...final,content:{content_type:"reasoning_recap"}}], "done", "settled", "unknown"],
    ["error-content-terminal", [progress, toolError, {...final,content:{content_type:"error"}}], "done", "unknown", "unknown"],
    ["system-error-terminal", [progress, toolError, {...final,content:{content_type:"system_error"}}], "done", "unknown", "unknown"],
    ["cancelled-terminal", [progress, toolError, {...final,metadata:{reasoning_status:"reasoning_cancelled"}}], "done", "unknown", "unknown"],
    ["hidden-stop", [progress, toolError, {...stopped,channel:"analysis",metadata:{...stopped.metadata,is_visually_hidden_from_conversation:true}}], "done", "unknown", "unknown"],
    ["absent-channel-stop", [progress, toolError, {...stopped,channel:undefined}], "done", "unknown", "unknown"],
    ["error-content-stop", [progress, toolError, {...stopped,content:{content_type:"error"}}], "done", "unknown", "unknown"],
    ["cancelled-stop", [progress, toolError, {...stopped,metadata:{...stopped.metadata,reasoning_status:"reasoning_cancelled"}}], "done", "unknown", "unknown"],
    ["standalone-error-done", [{...final,content:{content_type:"system_error"},end_turn:false}], "done", "unknown", "unknown"],
    ["standalone-cancelled-done", [{...final,metadata:{reasoning_status:"reasoning_cancelled"},end_turn:false}], "done", "unknown", "unknown"],
    ["no-terminal", [progress, toolError], "done", "settled", "unknown"],
    ["nonterminal-final", [progress, toolError, {...final, end_turn:false}], "done", "settled", "unknown"],
    ["unfinished-tool", [progress, {...toolError, status:"in_progress"}, final], "done", "settled", "settled"],
    ["partial-tool", [progress, {...toolError, status:"finished_partial_completion"}, final], "done", "settled", "settled"],
    ["unknown-tool", [progress, {...toolError, status:"future_status"}, final], "done", "settled", "settled"],
    ["interrupted-tool", [progress, {...toolError,metadata:{is_error:true,finish_details:{type:"interrupted"}}}, final], "done", "settled", "settled"],
    ["terminal-tool", [progress, {...toolError,end_turn:true}, final], "done", "settled", "settled"],
    ["assistant-error", [progress, {...toolError, author:{role:"assistant"}}, final], "done", "settled", "settled"],
    ["distinct-unresolved", [progress, toolError, {...progress,id:"unresolved",status:"in_progress"}, final], "done", "settled", "settled"],
    ["error-after-terminal", [progress, final, {...toolError,metadata:{is_error:true,is_visually_hidden_from_conversation:true}}], "done", "settled", "unknown"],
    ["contradictory-terminal", [progress, toolError, final, stopped], "done", "unknown", "unknown"],
    ["visible-after-terminal", [progress, toolError, final, {...progress,id:"late"}], "done", "settled", "unknown"],
    ["eof", [progress, toolError, final], "eof", "unknown", "settled"],
    ["abort", [progress, toolError, final], "aborted", "unknown", "settled"],
  ];
  for (const [label, messages, reason, expectedLive, expectedGraph, expectedText = "answer"] of cases) {
    let graph, originalCallbacks, status = "COMPLETE", graphReads = 0, time = 100000;
    const chat = "delivery-chat", lane = `original-${label}`;
    const env = createMockEnv({now:()=>time, apiMap:{
      "GET /backend-api/me": {status:200,body:{account_id:"account"}},
      [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:()=>({status})},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:()=>{graphReads++;return graph;}},
    }, completionBehavior(args){
      args.onEarlyStreamHandoff(chat);
      if (args.request.conversation_id === chat) {
        args.onUpdate({type:"message",conversationId:chat,message:{...final,id:"successor-answer"}});
        args.onComplete({reason:"done"});
        return {streamRequestId:"successor-stream"};
      }
      originalCallbacks=args;
      for (const message of messages) {
        const update={type:"message",conversationId:chat,message};
        args.onDecodedEvent({update}); args.onUpdate(update);
      }
      args.onComplete({reason});
      return {streamRequestId:"original-stream"};
    }});
    const live=await env.driver.sendMessage({lane_id:lane,prompt:"original",wait_ms:1000});
    const original={lane_id:lane,chat_id:chat,account_id:"account",project_id:null,
      user_message_id:live.user_message_id,parent_message_id:live.parent_message_id};
    assert.equal(env.startCalls.length,1,label);
    assert.equal(live.user_message_id,env.startCalls[0].request.messages[0].id,label);
    const root=live.parent_message_id, user=live.user_message_id;
    graph={conversation_id:chat,gizmo_id:null,current_node:user,mapping:{
      [root]:{id:root,parent:null,message:null},
      [user]:{id:user,parent:root,message:msg(user,"user",null,complete,false)},
    }};
    for(const message of messages){
      graph.mapping[message.id]={id:message.id,parent:graph.current_node,message};
      graph.current_node=message.id;
    }
    // Cold graph recovery cannot use a live callback or a later user's answer.
    const cold=createMockEnv({apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"account"}},
      [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:()=>({status})},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:()=>graph},
    }});
    const proof=await cold.driver.observeChat(original);
    assert.deepEqual([live.state,proof.state],[expectedLive,expectedGraph],`${label} live and cold graph`);
    assert.equal(cold.startCalls.length,0,label);
    if(expectedGraph==="settled"){
      assert.equal(proof.message_id,"answer",label);
      assert.equal(proof.assistant_text,expectedText,label);
      assert.equal(proof.output_unavailable,!expectedText,label);
      if (expectedLive === "settled" && !expectedText) {
        assert.equal(live.assistant_text,"",label);
        assert.equal(live.output_unavailable,true,label);
      }
    }
    if(expectedLive==="settled" && expectedGraph==="unknown") {
      const hasFinal=["error-after-terminal","visible-after-terminal"].includes(label);
      assert.equal(live.assistant_text,hasFinal?"answer":"",label);
      assert.equal(!!live.output_unavailable,!hasFinal,label);
      if(label==="nonterminal-final") assert.ok(live.items.some(i=>i.kind==="partial_answer"&&i.text==="answer"));
    }
    if(expectedLive==="unknown"){
      const blocked=await env.driver.sendMessage({lane_id:"successor",chat_id:chat,prompt:"successor"});
      assert.equal(blocked.state,"rejected",label);
      assert.equal(blocked.error,"response_pending_unknown",label);
      assert.equal(blocked.executed,false,label);
      assert.equal(env.startCalls.length,1,label);
      assert.equal(graphReads,0,"unknown fence must not auto-query or resend");
      time+=6000;
      status="IS_STREAMING";
      assert.equal((await env.driver.observeChat(original)).state,"unknown",label);
      assert.equal(env.startCalls.length,1,label);
      status="COMPLETE";
      time+=6000;
      const recovered=await env.driver.observeChat(original);
      assert.equal(recovered.state,expectedGraph,`${label} original recovery`);
      assert.equal(env.startCalls.length,1,label);
      if(expectedGraph==="unknown"){
        const before=graphReads;
        const stillBlocked=await env.driver.sendMessage({lane_id:"successor-after-observe",chat_id:chat,prompt:"successor"});
        assert.equal(stillBlocked.state,"rejected",label);
        assert.equal(stillBlocked.error,"response_pending_unknown",label);
        assert.equal(stillBlocked.executed,false,label);
        assert.equal(env.startCalls.length,1,label);
        assert.equal(graphReads,before,label);
      }
      if(expectedGraph==="settled"){
        assert.equal(recovered.user_message_id,user,label);
        assert.equal(recovered.assistant_text,expectedText,label);
        assert.equal(Boolean(recovered.output_unavailable),!expectedText,label);
        assert.equal(recovered.parent_message_id,root,label);
        assert.equal(recovered.message_id,"answer",label);
        // A lost stream can release only the same original operation. A
        // late callback cannot reopen it or poison its distinct successor.
        originalCallbacks.onError({responseStatus:429,message:"late original error"});
        originalCallbacks.onComplete({reason:"eof"});
        assert.equal((await env.driver.observeChat({...original,local_only:true})).state,"settled",label);
        time+=6000;
        const successor=await env.driver.sendMessage({lane_id:"safe-successor",chat_id:chat,
          expected_head:recovered.remote_head,prompt:"distinct successor",wait_ms:1000});
        assert.equal(successor.state,"settled",label);
        assert.equal(env.startCalls.length,2,label);
        assert.equal(env.startCalls[1].request.parent_message_id,graph.current_node,label);
        assert.notEqual(successor.user_message_id,user,label);
        originalCallbacks.onUpdate({type:"message",conversationId:chat,message:{...final,id:"foreign-late"}});
        assert.equal((await env.driver.observeChat({...original,local_only:true})).message_id,"answer",label);
        assert.equal((await env.driver.observeChat({lane_id:"safe-successor",chat_id:chat,local_only:true})).message_id,"successor-answer",label);
      }
    }
  }
});

// D3: public eligibility is common to exact terminal, live publication, cold
// original graph and history. All bodies/metadata are synthetic. Preserve the
// actual native callback pair and exact admitted original identity.
const deliveryMessage = (id, extra = {}) => ({id, author:{role:"assistant"}, recipient:"all", channel:"final",
  status:"finished_successfully", end_turn:undefined, metadata:{}, content:{content_type:"text",parts:[id]}, ...extra});
const deliveryToolError = deliveryMessage("tool-error", {author:{role:"tool"}, channel:"commentary", end_turn:false, metadata:{is_error:true}});
const deliveryTerminal = deliveryMessage("qualified-final", {end_turn:true});
const deliveryEmpty = deliveryMessage("qualified-empty", {end_turn:true, content:{content_type:"text",parts:[" "]}});
const deliveryExcluded = [
  deliveryMessage("feedback", {end_turn:true, metadata:{post_response_feedback:null, rich_reasoning_titles:["EXCLUDED_TITLE"]}}),
  deliveryMessage("client-only", {end_turn:true, metadata:{clientOnlyMessage:false, rich_reasoning_titles:["EXCLUDED_TITLE"]}}),
  deliveryMessage("split-skip", {end_turn:true, content:{content_type:"text",parts:[":: SKIP_","COMPLETION ::"]}, metadata:{reasoning_title:"EXCLUDED_TITLE"}}),
  deliveryMessage("text-skip", {end_turn:true, content:{content_type:"text",text:"skip_notification",parts:["EXCLUDED_PAYLOAD"]}}),
  deliveryMessage("json-skip", {end_turn:true, content:{content_type:"text",parts:['{"type":"skip_notification"}']}}),
  deliveryMessage("commentary-skip", {channel:"commentary", content:{content_type:"text",parts:[":: SKIP_COMPLETION ::"]}}),
  deliveryMessage("commentary-feedback", {channel:"commentary", metadata:{post_response_feedback:{}}}),
  deliveryMessage("client-recap", {content:{content_type:"reasoning_recap",content:"EXCLUDED_RECAP"}, metadata:{clientOnlyMessage:{}}}),
  deliveryMessage("feedback-thought", {content:{content_type:"thoughts",thoughts:[{summary:"EXCLUDED_THOUGHT",finished:true}]}, metadata:{post_response_feedback:{}}}),
  deliveryMessage("client-analysis", {channel:"analysis",metadata:{clientOnlyMessage:{}}}),
  deliveryMessage("client-mcp", {recipient:"TermuxFixture.example",metadata:{clientOnlyMessage:{},chatgpt_sdk:{}}}),
];

async function deliveryProjection(updates, {preserveText=false, reason="done", graphMessages=null, nativeCandidate=null}={}) {
  const chat="d3-synthetic-chat", lane="d3-original";
  let graph, callback, reads=0, coldReads=0, statusReads=0, graphReads=0;
  const streamMessages=[];
  let accountId = "d3-account";
  const perUpdate=[];
  const apiMap={
    "GET /backend-api/me":{status:200,body:()=>({account_id:accountId})},
    [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:()=>{statusReads++;return {status:"COMPLETE"};}},
    [`GET /backend-api/conversation/${chat}`]:{status:200,body:()=>{graphReads++;return graph;}},
  };
  const env=createMockEnv({apiMap,afterBackendCall(){reads++;},completionBehavior(args){
    callback=args; args.onEarlyStreamHandoff(chat);
    if(typeof updates==="function") updates=updates(args.request);
    for(const fixture of updates){
      const envelope=fixture?.callbackEnvelope;
      const message=envelope?.message ?? fixture;
      streamMessages.push(message);
      const before=env.streamUpdates.length;
      const update=envelope?.update ?? {type:"message",conversationId:chat,message};
      args.onDecodedEvent(envelope?.event ?? {update});args.onUpdate(update);
      perUpdate.push(env.streamUpdates.slice(before));
    }
    const beforeDone=env.streamUpdates.length;
    args.onComplete({reason});
    assert.deepEqual(env.streamUpdates.slice(beforeDone).filter(e=>e.kind==="item_upsert"||e.kind==="item_remove"),[]);
    return {streamRequestId:"d3-original-request"};
  }});
  const live=await env.driver.sendMessage({lane_id:lane,prompt:"synthetic",push_events:true,preserve_text:preserveText,
    ...(nativeCandidate?{native_candidate:nativeCandidate}:{})});
  const root=live.parent_message_id,user=live.user_message_id;
  graph={conversation_id:chat,gizmo_id:null,current_node:root,mapping:{
    [root]:{id:root,parent:null,message:null},
  }};
  for(const input of callback.request.messages){
    graph.mapping[input.id]={id:input.id,parent:graph.current_node,message:{...deliveryMessage(input.id),...input}};
    graph.current_node=input.id;
  }
  // Graph contains the latest revision of each native message, not the callback log.
  for(const message of graphMessages ?? new Map(streamMessages.map(m=>[m.id,m])).values()){
    if(callback.request.messages.some(input=>input.id===message.id)){graph.mapping[message.id].message=message;continue;}
    graph.mapping[message.id]={id:message.id,parent:graph.current_node,message};graph.current_node=message.id;
  }
  const makeColdEnv=afterBackendCall=>createMockEnv({apiMap,afterBackendCall});
  const coldEnv=makeColdEnv(()=>{coldReads++;});
  const origin={lane_id:lane,chat_id:chat,account_id:"d3-account",project_id:null,user_message_id:user,parent_message_id:root};
  const cold=await coldEnv.driver.observeChat(origin);
  assert.equal(env.startCalls.length,1);assert.equal(reads,1);assert.equal(coldEnv.startCalls.length,0);assert.equal(coldReads,3);
  assert.equal(statusReads,1);assert.equal(graphReads,1);assert.equal(env.stopCalls.length,0);
  if(cold.state==="unknown") {
    assert.equal(cold.user_message_id,undefined);assert.equal(cold.parent_message_id,undefined);
  } else {
    assert.equal(cold.user_message_id,user);assert.equal(cold.parent_message_id,root);
  }
  const history=await coldEnv.driver.readChat({chat_id:chat});
  assert.equal(coldReads,4);assert.equal(graphReads,2); // explicit history call only
  return {live,cold,history,events:env.streamUpdates,perUpdate,callback,graph,env,origin,preserveText,makeColdEnv,
    setAccount: id => { accountId = id; },
    counts:()=>({reads,coldReads,statusReads,graphReads,starts:env.startCalls.length,stops:env.stopCalls.length})};
}

function latestPublicEvents(events) {
  const latest=new Map();
  for(const e of events){
    if(e.kind==="item_upsert") {
      assert.ok(e.order==="keep"||e.order==="tail");
      if(e.order==="tail") latest.delete(e.item_id);
      latest.set(e.item_id,e);
    } else if(e.kind==="item_remove") latest.delete(e.item_id);
  }
  return latest;
}

function assertLiveOutput(h,text,terminal) {
  assert.equal(h.live.state,"settled");
  assert.equal(h.live.assistant_text,text);
  assert.equal(!!h.live.output_unavailable,!text);
  assert.equal(h.live.message_id,terminal);
  assert.equal(h.live.remote_head,undefined);
  const actual=h.live.items.filter(i=>i.kind==="answer");
  assert.equal(actual.map(i=>i.text).join("\n\n"),text);
  // Exact answers and done-only qualification are snapshot-only. All
  // actual committed answers remain in callback order unless settlement
  // rejects the joined raw bound (which cannot retract delivered events).
  const latest=[...latestPublicEvents(h.events).values()];
  if(h.preserveText) {
    assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&["answer","partial_answer"].includes(e.item_kind)));
  } else if(h.live.error!=="native_content_bound") {
    const finals=latest.filter(e=>e.item_kind==="answer"&&e.committed);
    assert.deepEqual(finals.map(e=>[e.item_id,e.text]),Array.from(actual.filter(i=>finals.some(e=>e.item_id===i.id)),i=>[i.id,i.text]));
    for(const i of actual) assert.ok(latest.some(e=>e.item_id===i.id&&e.item_kind==="answer"&&e.text===i.text),i.id);
  }
}

function assertColdOutput(h,text,terminal) {
  assert.equal(h.cold.state,"settled");assert.equal(h.cold.assistant_text,text);
  assert.equal(!!h.cold.output_unavailable,!text);assert.equal(h.cold.message_id,terminal);
  assert.equal(h.cold.remote_head,h.graph.current_node);
}

function assertDeliveryOutput(h,text,terminal) {
  assertLiveOutput(h,text,terminal);
  assertColdOutput(h,text,terminal);
}

test("D3 excluded native records never publish answers, progress or history", async () => {
  for(const bad of deliveryExcluded){
    for(const terminal of [deliveryTerminal,deliveryEmpty]){
      const h=await deliveryProjection([deliveryToolError,bad,terminal]);
      assertDeliveryOutput(h,terminal===deliveryTerminal?"qualified-final":"",terminal.id);
      assert.ok(!h.history.messages.some(m=>m.id===bad.id),bad.id);
      assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&(e.text.includes("EXCLUDED_")||e.text.includes(bad.id)||e.text.includes("TermuxFixture")||e.text.includes("SKIP_COMPLETION")||e.text.includes("skip_notification"))),bad.id);
      assert.ok(!h.live.items.some(i=>i.id.includes(bad.id)),bad.id);
    }
  }
});

test("D3 same-ID visibility revisions remove pending answers and progress", async () => {
  for(const bad of deliveryExcluded.slice(0,6)){
    const visible=deliveryMessage(bad.id,{status:"in_progress",content:{content_type:"text",parts:["VISIBLE_DRAFT"]}});
    const h=await deliveryProjection([deliveryToolError,visible,bad,deliveryEmpty]);
    assertDeliveryOutput(h,"",deliveryEmpty.id);
    assert.ok(h.events.some(e=>e.kind==="item_upsert"&&e.item_id===`answer:${bad.id}`&&e.text==="VISIBLE_DRAFT"&&!e.committed));
    assert.ok(h.events.some(e=>e.kind==="item_remove"&&e.item_id===`answer:${bad.id}`));
    assert.ok(!h.history.messages.some(m=>m.id===bad.id));
    const reverse=await deliveryProjection([deliveryToolError,bad,{...visible,status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["VISIBLE_FINAL"]}}]);
    assertDeliveryOutput(reverse,"VISIBLE_FINAL",bad.id);
    assert.ok(!reverse.events.some(e=>e.kind==="item_upsert"&&(e.text.includes("EXCLUDED_")||e.text.includes("SKIP_COMPLETION")||e.text.includes("skip_notification")||e.text.includes(bad.id))));
  }
  for(const draft of [
    deliveryMessage("progress-revision",{status:"in_progress",channel:"commentary",content:{content_type:"text",parts:["VISIBLE_PROGRESS_DRAFT"]}}),
    deliveryMessage("progress-revision",{status:"in_progress",content:{content_type:"thoughts",thoughts:[{summary:"VISIBLE_PROGRESS_DRAFT"}]}}),
    deliveryMessage("progress-revision",{status:"in_progress",content:{content_type:"reasoning_recap",content:"VISIBLE_PROGRESS_DRAFT"}}),
  ]){
    const bad={...draft,status:"finished_successfully",metadata:{clientOnlyMessage:{}}};
    const h=await deliveryProjection([deliveryToolError,draft,bad,deliveryEmpty]);
    assertDeliveryOutput(h,"",deliveryEmpty.id);
    const event=h.events.find(e=>e.kind==="item_upsert"&&e.text==="VISIBLE_PROGRESS_DRAFT");assert.ok(event);assert.equal(event.committed,false);
    assert.ok(h.events.some(e=>e.kind==="item_remove"&&e.item_id===event.item_id));
    assert.ok(!h.live.items.some(i=>i.id===event.item_id));
    assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&e.item_id===event.item_id&&e.committed));
  }
});

test("D3 exact native skip forms do not suppress ordinary literal text", async () => {
  for(const text of ["SKIP_COMPLETION", "skip_completion", ":: SKIP_COMPLETION :: followed by explanation", "skip_notification is a marker", '{"type":"skip_notification","reason":"public explanation"}', '{"type":"skip_notification","reason":null}', '{"type":"skip_notification","reason":""}', '```json\n{"type":"skip_notification"}\n```']){
    const terminal={...deliveryTerminal,content:{content_type:"text",parts:[text]}};
    const h=await deliveryProjection([deliveryToolError,terminal]);assertDeliveryOutput(h,text,terminal.id);
    assert.equal(h.history.messages.at(-1).text,text);
  }
  const commentary=deliveryMessage("literal-commentary",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["skip_notification"]}});
  const h=await deliveryProjection([deliveryToolError,commentary,deliveryTerminal]);assertDeliveryOutput(h,"qualified-final",deliveryTerminal.id);
  assert.ok(h.live.items.some(i=>i.kind==="commentary"&&i.text==="skip_notification"));
  assert.ok(h.events.some(e=>e.kind==="item_upsert"&&e.item_kind==="commentary"&&e.text==="skip_notification"));
});

test("D3 exact original multipart and nontext terminal projection", async () => {
  const parts=[deliveryMessage("first-part",{content:{content_type:"text",parts:["repeat"]}}),
    deliveryMessage("second-part",{content:{content_type:"text",parts:["repeat"]}}),
    {...deliveryTerminal,content:{content_type:"text",parts:["last","line"]}}];
  for(const preserveText of [false,true]){
    const h=await deliveryProjection([deliveryToolError,...parts],{preserveText});
    assertDeliveryOutput(h,"repeat\n\nrepeat\n\nlast\nline",deliveryTerminal.id);
    assert.equal(h.history.messages.filter(m=>m.text==="repeat").length,2);
  }
  for(const content of [undefined,{content_type:"text",parts:[]},{content_type:"multimodal_text",parts:[{content_type:"image_asset_pointer",asset_pointer:"fixture-asset"}]},{content_type:"code",parts:["NONANSWER_CODE"]}]){
    const terminal={...deliveryEmpty,content};
    const h=await deliveryProjection([deliveryToolError,...deliveryExcluded.slice(0,5),terminal]);assertDeliveryOutput(h,"",terminal.id);
    assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&e.item_kind==="answer"));
  }
  const multimodal={...deliveryTerminal,content:{content_type:"multimodal_text",parts:["public text",{content_type:"image_asset_pointer"}]}};
  assertDeliveryOutput(await deliveryProjection([deliveryToolError,multimodal]),"public text",multimodal.id);
  const unsupported=deliveryMessage("unsupported-channel",{channel:"future_channel",end_turn:true});
  assertDeliveryOutput(await deliveryProjection([deliveryToolError,unsupported,deliveryTerminal]),"qualified-final",deliveryTerminal.id);
});

test("D3 done without public output and qualified stop preserve outcome, not visibility", async () => {
  // Exact done is valid end evidence when no earlier item error requires an
  // explicit terminal; cold recovery cannot infer the same proof.
  for(const bad of deliveryExcluded.slice(0,5)){
    const h=await deliveryProjection([bad]);
    assert.equal(h.live.state,"settled");assert.equal(h.live.assistant_text,"");assert.equal(h.live.output_unavailable,true);
    assert.equal(h.cold.state,"unknown");assert.ok(!h.events.some(e=>e.kind==="item_upsert"));
  }
  const stopped=deliveryMessage("qualified-stop",{end_turn:true,status:"finished_partial_completion",metadata:{finish_details:{type:"interrupted",reason:"client_stopped"}}});
  const h=await deliveryProjection([deliveryToolError,deliveryExcluded[0],stopped]);
  assert.deepEqual([h.live.state,h.cold.state],["stopped","stopped"]);
  assert.equal(h.live.message_id,stopped.id);assert.equal(h.cold.message_id,stopped.id);
  assert.equal(h.live.assistant_text,"");assert.equal(h.cold.assistant_text,"");
  assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&e.item_kind==="answer"));
});

// W3-A historical and reservation diagnostics: use the actual driver and
// existing fixture. A later local lane is not proof of the earlier origin.
function w3ExactFixture({completionBehavior, startupBehavior, stopBehavior} = {}) {
  const chat = "w3-exact-chat", account = "w3-account", project = "w3-project";
  const message = (id, role, text, extra = {}) => ({id, author:{role}, recipient:"all",
    status:"finished_successfully", content:{content_type:"text", parts:[text]}, ...extra});
  const final = (id, text) => message(id, "assistant", text, {channel:"final", end_turn:true});
  const graph = {conversation_id:chat, gizmo_id:project, current_node:"a2", mapping:{
    root:{id:"root", parent:null, message:null},
    u:{id:"u", parent:"root", message:message("u", "user", "original user")},
    a:{id:"a", parent:"u", message:final("a", "ORIGINAL \u20ac")},
    u2:{id:"u2", parent:"a", message:message("u2", "user", "later user")},
    a2:{id:"a2", parent:"u2", message:final("a2", "LATER")},
  }};
  const origin = {lane_id:"old-original", chat_id:chat, account_id:account, project_id:project,
    parent_message_id:"root", user_message_id:"u"};
  const status = {status:200, body:{status:"IDLE"}};
  const graphRoute = {status:200, body:graph};
  const reads = [];
  let currentAccount = account, callback;
  const env = createMockEnv({electron:true, now:()=>100000,
    nativeIdentity:()=>({id:currentAccount, userId:"fixture-display"}), nativeGuard:()=>currentAccount,
    afterBackendCall:(url,opts)=>reads.push([url,opts.headers?.["X-OpenAI-Expected-Account-Id"]]),
    startupBehavior, stopBehavior, completionBehavior(args) {
      callback = args;
      args.onEarlyStreamHandoff(chat);
      if (completionBehavior) return completionBehavior(args);
      args.onComplete({reason:"eof"});
      return {streamRequestId:"w3-stream"};
    }, apiMap:{[`GET /backend-api/conversation/${chat}`]:graphRoute,
      [`GET /backend-api/conversation/${chat}/stream_status`]:status}});
  const send = (lane_id = "historical-lane") => env.driver.sendMessage({chat_id:chat, lane_id,
    expected_account_id:account, project_id:project, expected_head:"a2", prompt:"fixture", wait_ms:0});
  const local = lane_id => env.driver.observeChat({lane_id, chat_id:chat, local_only:true});
  const readiness = () => env.driver.observeChat({chat_id:chat, account_id:account, project_id:project});
  return {env, graph, origin, graphRoute, status, reads, send, local, readiness,
    setAccount:id=>{currentAccount=id;}, callback:()=>callback};
}

test("W3 exact original recovery ignores only unrelated historical UNKNOWN", async () => {
  const h = w3ExactFixture();
  const sent = await h.send();
  assert.equal(sent.state, "unknown");
  assert.equal(sent.error, "completion_outcome_unknown");
  const before = await h.local(sent.lane_id);
  const readCount = h.reads.length;
  const ready = await h.readiness();
  assert.equal(ready.error, "response_pending_unknown");
  assert.equal(h.reads.length, readCount);
  const recovered = await h.env.driver.observeChat(h.origin);
  console.log("W3_EXACT", JSON.stringify({state:recovered.state,error:recovered.error,
    answer:recovered.assistant_text,head:recovered.remote_head,reads:h.reads.length-readCount}));
  assert.equal(recovered.state, "settled");
  for (const [key,value] of Object.entries(h.origin)) assert.equal(recovered[key],value,key);
  assert.equal(recovered.message_id,"a");
  assert.equal(recovered.assistant_text,"ORIGINAL \u20ac");
  assert.equal(recovered.remote_head,null);
  assert.equal(recovered.generating,false);
  assert.equal(recovered.output_unavailable,false);
  assert.equal(h.reads.length,readCount+2);
  assert.ok(h.reads.every(([,pin])=>pin===h.origin.account_id));
  const blocked = await h.send("fresh-report");
  assert.equal(blocked.error,"response_pending_unknown");
  assert.equal(blocked.executed,false);
  assert.equal((await h.readiness()).error,"response_pending_unknown");
  assert.deepEqual(await h.local(sent.lane_id),before);
  assert.equal(h.env.startCalls.length,1);
  assert.equal(h.env.nativeAttempts.length,1);
  assert.equal(h.env.stopCalls.length,0);
});

test("W3 historical UNKNOWN does not weaken exact graph and identity fences", async () => {
  for (const mode of ["busy", "stream-unknown", "foreign-chat", "foreign-project", "account",
    "missing-parent", "missing-user", "incomplete-head", "missing-ancestor", "later-only", "same-anchor", "rate"]) {
    const h = w3ExactFixture();
    const sent = await h.send();
    assert.equal(sent.state,"unknown",mode);
    const before = await h.local(sent.lane_id);
    const origin = {...h.origin};
    if (mode === "busy") h.status.body = {status:"IS_STREAMING"};
    if (mode === "stream-unknown") h.status.body = {status:"FUTURE_STATUS"};
    if (mode === "foreign-chat") h.graph.conversation_id = "foreign";
    if (mode === "foreign-project") h.graph.gizmo_id = "foreign";
    if (mode === "account") h.setAccount("foreign");
    if (mode === "missing-parent") origin.parent_message_id = "absent";
    if (mode === "missing-user") origin.user_message_id = "absent";
    if (mode === "incomplete-head") h.graph.mapping.a2.message.status = "in_progress";
    if (mode === "missing-ancestor") delete h.graph.mapping.u;
    if (mode === "later-only") h.graph.mapping.a.message.end_turn = false;
    if (mode === "same-anchor") {
      // A different local lane already owns this admitted user ID. Even
      // a complete graph for it is not proof for an alias lane.
      origin.user_message_id = sent.user_message_id;
      origin.parent_message_id = sent.parent_message_id;
      const u = origin.user_message_id;
      h.graph.mapping[u] = {id:u,parent:origin.parent_message_id,message:{id:u,author:{role:"user"},
        status:"finished_successfully",content:{content_type:"text",parts:["fixture"]}}};
      h.graph.mapping.terminal = {id:"terminal",parent:u,message:{...h.graph.mapping.a2.message,id:"terminal"}};
      h.graph.current_node = "terminal";
    }
    if (mode === "rate") {h.status.status=429;h.status.headers={"retry-after":"17"};h.status.body={error:"fixture throttle"};}
    const observed = await h.env.driver.observeChat(origin);
    assert.equal(observed.state,"unknown",mode);
    assert.equal(observed.assistant_text??"","",mode);
    if (mode === "rate") {assert.equal(observed.error,"backend_http_429");assert.equal(observed.retry_after,"17");}
    assert.deepEqual(await h.local(sent.lane_id),before,mode);
    assert.equal(h.env.startCalls.length,1,mode);
    assert.equal(h.env.stopCalls.length,0,mode);
  }
});

test("W3 exact original recovery retains a distinct reservation and live lane", async () => {
  for (const mode of ["reservation","streaming"]) {
    let release, reached;
    const gate = new Promise(r=>release=r), atGate = new Promise(r=>reached=r);
    const h = w3ExactFixture({startupBehavior:mode === "reservation" ? async()=>{reached();await gate;} : undefined,
      completionBehavior(){reached();return {streamRequestId:"w3-live-stream"};}});
    const pending = h.send("active-lane");
    await atGate;
    try {
      const before = await h.local("active-lane");
      assert.equal(before.state,"in_progress");
      assert.equal((await h.readiness()).state,"busy");
      // Deliberately keep the status/graph idle and complete: the local
      // distinct reservation or live operation still must veto this proof.
      const observed = await h.env.driver.observeChat(h.origin);
      assert.equal(observed.state,"unknown");
      assert.equal(observed.error,"response_pending_unknown");
      const blocked = await h.send("new-lane");
      assert.equal(blocked.error,"generation_already_active");
      assert.equal(blocked.executed,false);
      assert.deepEqual(await h.local("active-lane"),before);
      assert.equal(h.env.startCalls.length,mode === "reservation" ? 0 : 1);
    } finally {
      release();
      await pending;
      h.callback()?.onComplete({reason:"done"});
    }
    assert.equal((await h.local("active-lane")).state,"settled");
    assert.equal(h.env.startCalls.length,1);
    assert.equal(h.env.stopCalls.length,0);
  }
});

test("W3 historical UNKNOWN with an in-flight stop remains a distinct effect obligation", async () => {
  let release, reached;
  const gate = new Promise(r=>release=r), stopping = new Promise(r=>reached=r);
  const h = w3ExactFixture({completionBehavior:()=>({streamRequestId:"w3-stop-stream"}),
    stopBehavior:async()=>{reached();await gate;}});
  const sent = await h.send("stopping-lane");
  assert.equal(sent.state,"in_progress");
  const pending = h.env.driver.stopGeneration({lane_id:sent.lane_id,chat_id:sent.chat_id});
  await stopping;
  try {
    h.callback().onComplete({reason:"eof"});
    const before = await h.local(sent.lane_id);
    assert.equal(before.state,"unknown");
    assert.equal((await h.env.driver.observeChat(h.origin)).state,"unknown");
    assert.deepEqual(await h.local(sent.lane_id),before);
    assert.equal(h.env.startCalls.length,1);
    assert.equal(h.env.stopCalls.length,1);
  } finally {release();await pending;}
});

// WV independently reproduced the returned-stop veto regression. Exercise both
// return orders using the existing completion fixture and real driver owner.
for (const mode of ["ack", "throw"]) {
  for (const order of ["before-eof", "after-eof"]) {
    test(`W3 WV returned stop ${mode} ${order} retains distinct UNKNOWN fence`, async () => {
      let release, reached;
      const gate = new Promise(r => release = r), entered = new Promise(r => reached = r);
      const h = w3ExactFixture({completionBehavior: () => ({streamRequestId:"wv-stop"}),
        stopBehavior: async () => { reached(); await gate; if (mode === "throw") throw new Error("fixture uncertain stop return"); }});
      const sent = await h.send("wv-distinct-stop");
      assert.equal(sent.state,"in_progress");
      const pending = h.env.driver.stopGeneration({lane_id:sent.lane_id,chat_id:sent.chat_id});
      await entered;
      const observe = () => h.env.driver.observeChat(h.origin);
      const fence = async state => {
        const snap = await h.local(sent.lane_id);
        assert.equal(snap.state,state);
        const read = await observe();
        assert.deepEqual(await h.local(sent.lane_id),snap);
        assert.equal(h.env.startCalls.length,1);
        assert.equal(h.env.stopCalls.length,1);
        assert.equal(h.env.cancelCalls.length,0);
        return read;
      };
      let during, returned, after;
      try {
        if (order === "after-eof") h.callback().onComplete({reason:"eof"});
        during = await fence(order === "after-eof" ? "unknown" : "in_progress");
        release();
        returned = await pending;
        assert.equal(returned.state,order === "after-eof" ? "unknown" : "in_progress");
        if (order === "before-eof") {
          assert.equal((await h.local(sent.lane_id)).state,"in_progress");
          h.callback().onComplete({reason:"eof"});
        }
        after = await fence("unknown");
        const snap = await h.local(sent.lane_id);
        // Neither observation nor a fresh send nor a new explicit stop may
        // create another effect from the unresolved UNKNOWN lane.
        const fresh = await h.send("wv-new");
        assert.equal(fresh.executed,false);
        assert.equal(fresh.error,"response_pending_unknown");
        assert.equal((await h.readiness()).error,"response_pending_unknown");
        assert.equal((await h.env.driver.stopGeneration({lane_id:sent.lane_id,chat_id:sent.chat_id})).state,"unknown");
        assert.deepEqual(await h.local(sent.lane_id),snap);
        assert.equal(h.env.startCalls.length,1);
        assert.equal(h.env.stopCalls.length,1);
        assert.equal(h.env.cancelCalls.length,0);
        console.log("WV_STOP_RETURN",JSON.stringify({mode,order,during:during.state,after:after.state,error:after.error,distinct:snap.state,fresh:fresh.error,starts:h.env.startCalls.length,stops:h.env.stopCalls.length}));
        assert.equal(during.state,"unknown");
        assert.equal(during.error,"response_pending_unknown");
        assert.equal(after.state,"unknown");
        assert.equal(after.error,"response_pending_unknown");
        assert.equal(after.assistant_text ?? "","");
      } finally { release(); await pending; }
    });
  }
}

test("W3 exact original recovery rejects a newly occupied and cancelled original lane", {timeout:5000}, async () => {
  const h = w3ExactFixture();
  let release;
  h.graphRoute.wait = new Promise(r=>release=r);
  const observing = h.env.driver.observeChat(h.origin);
  while (h.reads.length < 2) await new Promise(r=>setImmediate(r));
  const pending = h.send(h.origin.lane_id);
  try {
    assert.equal((await h.local(h.origin.lane_id)).state,"in_progress");
    const stopped = await h.env.driver.stopGeneration({lane_id:h.origin.lane_id,chat_id:h.origin.chat_id});
    assert.equal(stopped.state,"rejected");
    assert.equal(stopped.executed,false);
  } finally {release();await pending;}
  const observed = await observing;
  assert.equal(observed.state,"unknown");
  assert.equal(observed.error,"dispatch_identity_changed");
  assert.equal(h.env.startCalls.length,0);
  assert.equal(h.env.stopCalls.length,0);
  assert.equal((await h.local(h.origin.lane_id)).state,"rejected");
});

test("D3 EOF keeps the original fence until exact graph recovery", async () => {
  for(const terminal of [deliveryTerminal,deliveryEmpty]){
    const h=await deliveryProjection([deliveryToolError,deliveryExcluded[0],terminal],{reason:"eof"});
    assert.equal(h.live.state,"unknown");assert.equal(h.cold.state,"settled");
    const before=h.counts();
    const blocked=await h.env.driver.sendMessage({lane_id:"blocked-successor",chat_id:h.origin.chat_id,prompt:"synthetic"});
    assert.equal(blocked.executed,false);assert.equal(blocked.error,"response_pending_unknown");assert.deepEqual(h.counts(),before);
    h.setAccount("other-account");
    const mismatch = await h.env.driver.observeChat(h.origin);
    assert.equal(mismatch.state, "unknown");
    assert.equal(mismatch.error, "pinned_account_mismatch");
    assert.deepEqual(h.counts(), {...before, reads:before.reads+1});
    const stillBlocked = await h.env.driver.sendMessage({lane_id:"wrong-account-successor",chat_id:h.origin.chat_id,prompt:"synthetic"});
    assert.equal(stillBlocked.executed, false);
    assert.equal(stillBlocked.error, "response_pending_unknown");
    assert.deepEqual(h.counts(), {...before, reads:before.reads+1});

    h.setAccount(h.origin.account_id);
    const recovered=await h.env.driver.observeChat(h.origin);
    assert.equal(recovered.state,"settled");assert.equal(recovered.message_id,terminal.id);
    assert.equal(recovered.assistant_text,h.cold.assistant_text);assert.equal(!!recovered.output_unavailable,!!h.cold.output_unavailable);
    assert.equal(recovered.remote_head,h.cold.remote_head);
    assert.deepEqual(h.counts(), {...before, reads:before.reads+4,
      statusReads:before.statusReads+1, graphReads:before.graphReads+1});
    h.callback.onError({responseStatus:429,message:"late synthetic"});h.callback.onComplete({reason:"eof"});
    h.callback.onUpdate({type:"message",conversationId:h.origin.chat_id,message:deliveryMessage("LATE_MUST_NOT_PUBLISH")});
    const local=await h.env.driver.observeChat({...h.origin,local_only:true});
    assert.deepEqual(JSON.parse(JSON.stringify(local)),JSON.parse(JSON.stringify(recovered)));
    assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&(e.text.includes("feedback")||e.text.includes("LATE_MUST_NOT_PUBLISH"))));
    console.log("D3_RECOVERY_COUNTS",terminal.id,JSON.stringify({before,after:h.counts()}));
  }
});

test("D4 public source revisions retain actual eligibility order, independent of graph order", async () => {
  const a=deliveryMessage("first",{content:{content_type:"text",parts:["FIRST"]}});
  const b=deliveryMessage("second",{content:{content_type:"text",parts:["SECOND"]}});
  const expected="FIRST\n\nSECOND\n\nqualified-final";
  const excluded=[
    {...a,metadata:{clientOnlyMessage:{}}},
    {...a,metadata:{post_response_feedback:null}},
    {...a,metadata:{is_visually_hidden_from_conversation:true}},
    {...a,metadata:{is_visually_hidden_reasoning_group:true}},
    {...a,content:{content_type:"text",parts:[":: SKIP_COMPLETION ::"]}},
    {...a,channel:"future_channel"},
  ];
  for(const preserveText of [false,true]) {
    for(const bad of excluded) {
      for(const updates of [[deliveryToolError,a,b,bad,a,deliveryTerminal], [deliveryToolError,bad,b,a,deliveryTerminal]]) {
        const h=await deliveryProjection(updates,{preserveText});
        assertLiveOutput(h,"SECOND\n\nFIRST\n\nqualified-final",deliveryTerminal.id);
        assert.equal(h.cold.state,"settled");assert.equal(h.cold.assistant_text,expected);
        assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&e.text.includes("SKIP_COMPLETION")));
      }
      const h=await deliveryProjection([deliveryToolError,a,b,bad,deliveryTerminal],{preserveText});
      assertDeliveryOutput(h,"SECOND\n\nqualified-final",deliveryTerminal.id);
    }
    const h=await deliveryProjection([deliveryToolError,{...a,status:"in_progress"},b,a,deliveryTerminal],{preserveText});
    assertLiveOutput(h,"SECOND\n\nFIRST\n\nqualified-final",deliveryTerminal.id);
    assertColdOutput(h,expected,deliveryTerminal.id);
    const revised={...a,content:{content_type:"text",parts:["FIRST REVISED"]}};
    const h2=await deliveryProjection([deliveryToolError,a,b,revised,deliveryTerminal],{preserveText});
    assertLiveOutput(h2,"SECOND\n\nFIRST REVISED\n\nqualified-final",deliveryTerminal.id);
    assertColdOutput(h2,"FIRST REVISED\n\nSECOND\n\nqualified-final",deliveryTerminal.id);
  }
});

test("D4 rotated graph hints do not reinterpret scoped callback order", async () => {
  const a=deliveryMessage("first",{status:"in_progress",content:{content_type:"text",parts:["FIRST"]}});
  const b=deliveryMessage("second",{content:{content_type:"text",parts:["SECOND"]}});
  const terminal={...a,status:"finished_successfully",end_turn:true};
  const bRev={...b,content:{content_type:"text",parts:["SECOND REVISED"]}};
  for(const preserveText of [false,true]) {
    const h=await deliveryProjection([deliveryToolError,a,b,terminal,terminal,bRev],{preserveText,graphMessages:[deliveryToolError,bRev,terminal]});
    assertLiveOutput(h,"FIRST\n\nSECOND REVISED",terminal.id);
    assert.equal(h.cold.state,"settled");assert.equal(h.cold.assistant_text,"SECOND REVISED\n\nFIRST");
    // Explicit parent_id rotation from native PF: first->second becomes
    // second->first; second inherits first's former parent. A later absent
    // hint is a same-ID update, not a fresh placement.
    const pa={...a,metadata:{parent_id:deliveryToolError.id}};
    const pb={...b,metadata:{parent_id:a.id}};
    const pt={...terminal,metadata:{parent_id:b.id}};
    const h2=await deliveryProjection([deliveryToolError,pa,pb,pt,pt,{...bRev,metadata:{}}],{preserveText,graphMessages:[deliveryToolError,bRev,pt]});
    assertLiveOutput(h2,"FIRST\n\nSECOND REVISED",terminal.id);
    assert.equal(h2.cold.state,"settled");assert.equal(h2.cold.assistant_text,"SECOND REVISED\n\nFIRST");
  }
});

test("D4 one joined UTF-8 bound includes separators in live, preserve_text and cold graph", async () => {
  const limit=1024*1024;
  const pairs=[
    ["a".repeat(524287),"b".repeat(524286),limit-1],
    ["a".repeat(524287),"b".repeat(524287),limit],
    ["a".repeat(524287),"b".repeat(524288),limit+1],
    ["a".repeat(524288),"b".repeat(524288),limit+2],
    ["\uD55C".repeat(174762),"\u{1F600}".repeat(131072),limit],
    ["\uD55C".repeat(174762),"\u{1F600}".repeat(131072)+"x",limit+1],
  ];
  for(const preserveText of [false,true]) for(const [first,last,bytes] of pairs) {
    const a=deliveryMessage("bound-a",{content:{content_type:"text",parts:[first]}});
    const b={...deliveryTerminal,id:"bound-b",content:{content_type:"text",parts:[last]}};
    const joined=first+"\n\n"+last;assert.equal(Buffer.byteLength(joined),bytes);
    const h=await deliveryProjection([deliveryToolError,a,b],{preserveText});
    assertDeliveryOutput(h,bytes<=limit?joined:"",b.id);
    if(bytes>limit){assert.equal(h.live.error,"native_content_bound");assert.ok(!h.live.items.some(i=>i.kind==="answer"));
      if(preserveText) assert.ok(!h.events.some(e=>e.kind==="item_upsert"&&e.item_kind==="answer"));}
  }
});

test("D5 optional raw parents do not veto scoped output; strict recovery uses actual graph", async () => {
  const a=deliveryMessage("a",{status:"in_progress",metadata:{parent_id:"x"}});
  const b=deliveryMessage("b",{metadata:{parent_id:deliveryToolError.id}});
  const x=deliveryMessage("x",{metadata:{parentId:b.id}});
  const absent={...a,status:"finished_successfully",end_turn:true,metadata:{}};
  const explicit={...absent,metadata:{parent_id:x.id}};
  for(const preserveText of [false,true]){
    const bad=await deliveryProjection([deliveryToolError,a,b,x,absent],{preserveText,graphMessages:[deliveryToolError,absent]});
    assertLiveOutput(bad,"b\n\nx\n\na",absent.id);assert.equal(bad.cold.state,"settled");assert.equal(bad.cold.assistant_text,"a");
    const rotated=await deliveryProjection([deliveryToolError,a,b,x,explicit],{preserveText,graphMessages:[deliveryToolError,b,x,explicit]});
    assertLiveOutput(rotated,"b\n\nx\n\na",explicit.id);
    assert.equal(rotated.cold.state,"settled");assert.equal(rotated.cold.assistant_text,"b\n\nx\n\na");
    const child={...b,metadata:{parent_id:a.id}};
    const hidden={...explicit,end_turn:false,metadata:{parent_id:x.id,clientOnlyMessage:{}}};
    const h=await deliveryProjection([deliveryToolError,a,child,x,hidden,hidden,absent],{preserveText,graphMessages:[deliveryToolError,child,x,absent]});
    assertLiveOutput(h,"b\n\nx\n\na",absent.id);
    assert.equal(h.cold.state,"settled");assert.equal(h.cold.assistant_text,"b\n\nx\n\na");
  }
});

test("D5 repeated placement hints and provisional terminal revisions keep separate projections", async () => {
  const a=deliveryMessage("a",{metadata:{parent_id:deliveryToolError.id}});
  const b=deliveryMessage("b",{metadata:{parent_id:a.id}});
  const x=deliveryMessage("x",{metadata:{parent_id:b.id}});
  const rotate={...a,metadata:{parentId:x.id}},end={...b,end_turn:true};
  const draft=deliveryMessage("draft",{status:"in_progress"});
  const interim=deliveryMessage("interim"),draftEnd={...draft,status:"finished_successfully",end_turn:true};
  const revoked={...draftEnd,end_turn:false};
  for(const preserveText of [false,true]){
    const changed=await deliveryProjection([deliveryToolError,a,b,x,rotate,rotate,end,end],{preserveText,graphMessages:[deliveryToolError,x,rotate,end]});
    assertLiveOutput(changed,"a\n\nb\n\nx",end.id);
    assert.equal(changed.cold.state,"settled");assert.equal(changed.cold.assistant_text,"x\n\na\n\nb");
    const confirmed={...interim,metadata:{parent_id:draft.id}};
    const bad=await deliveryProjection([deliveryToolError,draft,interim,draftEnd,confirmed],{preserveText,graphMessages:[deliveryToolError,draftEnd]});
    assertLiveOutput(bad,"interim\n\ndraft",draftEnd.id);
    assert.equal(bad.cold.state,"settled");assert.equal(bad.cold.assistant_text,"draft");
    assertDeliveryOutput(await deliveryProjection([deliveryToolError,draft,interim,draftEnd,revoked,deliveryTerminal],{preserveText,graphMessages:[deliveryToolError,revoked,interim,deliveryTerminal]}),"interim\n\nqualified-final",deliveryTerminal.id);
    const omitted={...revoked,end_turn:undefined};
    const h=await deliveryProjection([deliveryToolError,draft,interim,draftEnd,omitted,deliveryTerminal],{preserveText,graphMessages:[deliveryToolError,omitted,interim,deliveryTerminal]});
    assertLiveOutput(h,"interim\n\ndraft\n\nqualified-final",deliveryTerminal.id);
    assertColdOutput(h,"draft\n\ninterim\n\nqualified-final",deliveryTerminal.id);
  }
});

test("D7 affirmative foreign public user fences the original lane and later output", async () => {
  const later=deliveryMessage("later-user",{author:{role:"user"},channel:null,end_turn:false});
  const hidden={...later,metadata:{is_visually_hidden_from_conversation:true}};
  const next={...deliveryTerminal,id:"later-terminal",content:{content_type:"text",parts:["LATER"]}};
  const plain=deliveryMessage("original-no-end");
  for(const preserveText of [false,true]){
    for(const updates of [[deliveryToolError,later,next],[plain,later,next],[plain,later],[deliveryToolError,hidden,next,later]]){
      const h=await deliveryProjection(updates,{preserveText});
      assert.deepEqual([h.live.state,h.cold.state],["unknown","unknown"]);
      assert.equal(h.live.assistant_text,"");assert.equal(h.live.detail,"native completion lacks authoritative terminal evidence (contradicted:foreign_user)");
      const boundary=updates.indexOf(later);
      assert.ok(!h.perUpdate.slice(boundary).flat().some(e=>e.kind==="item_upsert"));
      if(updates.indexOf(next)>boundary) assert.ok(!h.events.some(e=>e.item_id===`answer:${next.id}`));
      const blocked=await h.env.driver.sendMessage({chat_id:h.origin.chat_id,lane_id:"foreign-blocked",prompt:"no replay"});
      assert.equal(blocked.error,"response_pending_unknown");assert.equal(h.env.startCalls.length,1);
    }
    const original=await deliveryProjection([deliveryToolError,deliveryTerminal,later,next],{preserveText});
    assert.deepEqual([original.live.state,original.cold.state],["unknown","settled"]);
    assert.equal(original.live.assistant_text,"");assert.equal(original.cold.message_id,deliveryTerminal.id);
    assert.equal(original.cold.assistant_text,"qualified-final");assert.equal(original.cold.remote_head,null);
    assert.ok(!original.events.some(e=>e.kind==="item_upsert"&&e.text.includes("LATER")));
    const hiddenRevision=await deliveryProjection([deliveryToolError,later,hidden,next],{preserveText});
    assert.equal(hiddenRevision.live.state,"unknown");assert.equal(hiddenRevision.cold.state,"settled");
    assert.equal(hiddenRevision.cold.assistant_text,"LATER");
    assert.ok(!hiddenRevision.events.some(e=>e.item_id===`answer:${next.id}`));
  }
});

test("D8 foreign visibility revision does not reopen a fenced stream", async () => {
  const user=deliveryMessage("d8-user",{author:{role:"user"},channel:null,end_turn:false});
  const hidden={...user,metadata:{is_visually_hidden_from_conversation:true}};
  const draft=deliveryMessage("d8-draft",{status:"in_progress",content:{content_type:"text",parts:["DRAFT"]}});
  const end={...draft,status:"finished_successfully",end_turn:true};
  const later=deliveryMessage("d8-later",{end_turn:true,content:{content_type:"text",parts:["LATER"]}});
  for(const preserveText of [false,true]){
    const restored=await deliveryProjection([deliveryToolError,user,draft,hidden,user,hidden,end],{preserveText});
    assert.deepEqual([restored.live.state,restored.cold.state],["unknown","settled"]);
    assert.equal(restored.cold.assistant_text,"DRAFT");
    assert.ok(!restored.events.some(e=>e.item_id===`answer:${draft.id}`));
    const resumed=await deliveryProjection([deliveryToolError,draft,user,later,end],{preserveText});
    assert.equal(resumed.live.state,"unknown");assert.equal(resumed.live.assistant_text,"");
    assert.ok(!resumed.events.some(e=>e.kind==="item_upsert"&&e.item_kind==="answer"&&e.committed));
    assert.equal(resumed.cold.state,"settled");assert.equal(resumed.cold.assistant_text,"DRAFT");
    assert.equal(resumed.cold.message_id,end.id);
    assert.ok(!resumed.events.some(e=>e.kind==="item_upsert"&&e.text.includes("LATER")));
    assert.equal(resumed.perUpdate[1].some(e=>e.kind==="item_upsert"&&e.item_id===`answer:${draft.id}`),!preserveText);
    assert.ok(resumed.perUpdate[2].some(e=>e.kind==="item_remove"&&e.item_id===`answer:${draft.id}`));
  }
});

test("D9 excluded source may become eligible again in observation order", async () => {
  const draft=deliveryMessage("d9-draft",{status:"in_progress"});
  const middle=deliveryMessage("d9-middle");
  const end={...draft,status:"finished_successfully",end_turn:true};
  const excluded={...end,metadata:{clientOnlyMessage:{}}};
  for(const preserveText of [false,true]){
    const h=await deliveryProjection([deliveryToolError,draft,middle,end,excluded,end],
      {preserveText,graphMessages:[deliveryToolError,middle,end]});
    assertLiveOutput(h,"d9-middle\n\nd9-draft",end.id);
    assert.ok(h.perUpdate[4].some(e=>e.kind==="item_remove"&&e.item_id===`answer:${draft.id}`));
    assert.equal(h.cold.state,"settled");assert.equal(h.cold.assistant_text,"d9-middle\n\nd9-draft");
    if(preserveText)assert.ok(!h.perUpdate.flat().some(e=>e.kind==="item_upsert"&&e.item_kind==="answer"));
    const initial=await deliveryProjection([deliveryTerminal],{preserveText});
    assertDeliveryOutput(initial,"qualified-final",deliveryTerminal.id);
    assert.equal(initial.events.filter(e=>e.kind==="item_upsert"&&e.item_id===`answer:${deliveryTerminal.id}`).length,preserveText?0:1);
  }
});


test("native submitted-user echoes anchor hintless hidden context and stream the linked answer", async () => {
  const context=deliveryMessage("post-anchor-context",{author:{role:"system"},channel:null,
    status:"finished_successfully",end_turn:false,metadata:{is_visually_hidden_from_conversation:true}});
  const end={...deliveryTerminal,metadata:{parent_id:context.id}};
  const draft={...end,status:"in_progress",end_turn:false,content:{content_type:"text",parts:["qualified"]}};
  const h=await deliveryProjection(request=>{
    const echo={...request.messages.at(-1),status:"finished_successfully"};
    const localInput={callbackEnvelope:{message:{...echo,status:"in_progress",metadata:{parent_id:"aaa2-server-root"}},
      update:{type:"message",message:{...echo,status:"in_progress",metadata:{parent_id:"aaa2-server-root"}},isInputMessage:true}}};
    return [localInput,echo,context,draft,end];
  });
  assertDeliveryOutput(h,"qualified-final",end.id);
  assert.deepEqual(h.perUpdate.slice(3).flat().filter(e=>e.item_id===`answer:${end.id}`)
    .map(e=>[e.kind,e.item_kind,e.text,e.committed]),[
    ["item_upsert","partial_answer","qualified",false],["item_upsert","answer","qualified-final",true],
  ]);
});

test("native isInputMessage local envelopes are ignored by message evidence while capturing chat_id", async () => {
  const h=await deliveryProjection(request=>{
    const user=request.messages.at(-1);
    const localInput={...user,status:"finished_partial_completion",metadata:{parent_id:"aaa2-local-root"}};
    const update={type:"message",message:localInput,isInputMessage:true};
    return [{callbackEnvelope:{message:localInput,event:{update,isInputMessage:true},update}},
      deliveryTerminal];
  },{graphMessages:[deliveryTerminal]});
  assertDeliveryOutput(h,"qualified-final",deliveryTerminal.id);
});

test("native linear fragment with merged_message_id settles without false contradiction", async () => {
  const fragment={...deliveryTerminal,id:"linear-fragment",metadata:{
    is_message_fragment:true,merged_message_id:"merged-container-id",
  }};
  const h=await deliveryProjection([fragment],{graphMessages:[fragment]});
  assertDeliveryOutput(h,"qualified-final",fragment.id);
});

test("native scoped revised terminal after commentary settles; cold graph still rejects contradictory order", async () => {
  const nativeCandidate={parent_message_id:"revision-root",messages:[
    {id:"native-user",role:"user",parts:["request"]},
  ]};
  const draft={...deliveryTerminal,id:"revised-terminal",status:"in_progress",end_turn:false};
  const terminal={...deliveryTerminal,id:draft.id};
  const commentary=deliveryMessage("visible-after-terminal",{channel:"commentary",status:"finished_successfully",
    end_turn:false,content:{content_type:"text",parts:["visible after terminal"]}});
  const h=await deliveryProjection(request=>{
    const user=request.messages.findLast(m=>m.author?.role==="user"&&
      m.metadata?.is_visually_hidden_from_conversation!==true);
    const first={...draft,metadata:{parent_id:user.id}};
    const later={...commentary,metadata:{parent_id:draft.id}};
    const revised={...terminal,metadata:{parent_id:user.id}};
    return [first,later,revised];
  },{nativeCandidate,graphMessages:[
    {...terminal,metadata:{parent_id:"native-user"}},
    {...commentary,metadata:{parent_id:terminal.id}},
  ]});
  assertLiveOutput(h,"qualified-final",terminal.id);
  assert.equal(h.cold.state,"unknown");
  assert.deepEqual(h.events.filter(e=>e.kind==="item_upsert").map(e=>[e.item_id,e.item_kind]),[
    [`answer:${draft.id}`,"partial_answer"],[`commentary:${commentary.id}`,"commentary"],[`answer:${terminal.id}`,"answer"],
  ]);
  assert.deepEqual(Array.from(h.live.items, i => i.kind), ["commentary", "answer"], "settled output must retain surviving meaningful observation order");
});

test("VA settled revisions retain meaningful positions, not duplicate or closure positions", async () => {
  const a=deliveryMessage("revision-a",{end_turn:true,content:{content_type:"text",parts:["A"]}});
  const b=deliveryMessage("revision-b",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["B"]}});
  const c={...b,id:"revision-c",content:{content_type:"text",parts:["C"]}};
  const draft={...a,status:"in_progress",end_turn:false};
  const partial={...draft,status:"finished_partial_completion"};
  const changed={...a,content:{content_type:"text",parts:["Revised A"]}};
  const asCommentary={...a,channel:"commentary",end_turn:false};
  const hidden={...a,metadata:{clientOnlyMessage:{}}};
  const final=["answer:revision-a","answer","A"];
  const revised=[final[0],final[1],"Revised A"];
  const progress=["commentary:revision-b","commentary","B"];
  const trailing=["commentary:revision-c","commentary","C"];
  const prefix=[final[0],"partial_answer","A"];
  const cases=[
    ["duplicate after trailing progress",[a,b,a],[final,progress]],
    ["same text explicit phase change",[draft,b,a,c,a],[progress,final,trailing]],
    ["same kind final closure",[{...a,status:"in_progress"},b,a,c],[progress,final,trailing]],
    ["stale unfinished hint",[a,b,draft,c],[final,progress,trailing]],
    ["stale same kind",[a,b,{...a,status:"in_progress"},c],[final,progress,trailing]],
    ["nonprefix revision",[a,b,changed,c,changed],[progress,revised,trailing]],
    ["reclassified and restored",[draft,b,asCommentary,c,a],[progress,trailing,final]],
    ["hidden then restored",[a,b,hidden,c,a],[progress,trailing,final]],
    ["same phase closure",[draft,b,partial,c],[prefix,progress,trailing]],
    ["eligible commentary streams immediately",[{...asCommentary,status:"in_progress"},b,asCommentary,c],
      [["commentary:revision-a","commentary","A"],progress,trailing]],
  ];
  for(const preserveText of [false,true]) for(const [label,updates,expected] of cases){
    const h=await deliveryProjection(updates,{preserveText});
    assert.equal(h.live.state,"settled",label);
    assert.deepEqual(Array.from(h.live.items,i=>[i.id,i.kind,i.text]),expected,label);
    if(!preserveText){
      const latest=[...latestPublicEvents(h.events).values()].filter(e=>e.committed);
      assert.deepEqual(latest.map(e=>[e.item_id,e.item_kind,e.text]),expected,label);
    } else {
      assert.ok(!h.perUpdate.flat().some(e=>e.kind==="item_upsert"&&["answer","partial_answer"].includes(e.item_kind)),label);
      assert.deepEqual(h.events.filter(e=>e.kind==="item_upsert"&&["answer","partial_answer"].includes(e.item_kind)),[],label);
    }
    for(let i=1;i<updates.length;i++) if(updates[i]===updates[i-1] || ((label==="duplicate after trailing progress"||label.startsWith("stale "))&&i===2))
      assert.ok(!h.perUpdate[i].some(e=>e.kind==="item_upsert"),label);
  }
});

test("same-text answer qualification preserves source order and explicit hint changes remain ordered", async () => {
  const a=deliveryMessage("order-a",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["$5"]}});
  const b=deliveryMessage("order-b",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["$6"]}});
  const partial={...a,status:"finished_successfully",end_turn:false};
  const hint={...a,end_turn:false};
  const committed={...a,status:"finished_successfully"};
  const changed={...partial,content:{content_type:"text",parts:["$7"]}};
  const cases=[
    ["done only",[a,b],[["answer:order-a","partial_answer","$5"],["answer:order-b","answer","$6"]]],
    ["explicit partial closure",[a,b,partial],[["answer:order-a","partial_answer","$5"],["answer:order-b","answer","$6"]]],
    ["explicit partial closure with text revision",[a,b,changed],[["answer:order-b","answer","$6"],["answer:order-a","partial_answer","$7"]]],
    ["explicit unfinished hint change",[a,b,hint],[["answer:order-b","answer","$6"],["answer:order-a","partial_answer","$5"]]],
    ["explicit later answer hint",[hint,b,a],[["answer:order-b","partial_answer","$6"],["answer:order-a","answer","$5"]]],
    ["qualified final after earlier partial",[partial,b,committed],[["answer:order-b","partial_answer","$6"],["answer:order-a","answer","$5"]]],
    ["committed phase change",[committed,b,partial],[["answer:order-b","answer","$6"],["answer:order-a","partial_answer","$5"]]],
  ];
  for(const [label,updates,expected] of cases){
    const h=await deliveryProjection(updates);
    assert.equal(h.live.state,"settled",label);
    assert.deepEqual(Array.from(h.live.items,x=>[x.id,x.kind,x.text]),expected,label);
  }
});

test("native second public user fences live scope; cold graph proves original boundary", async () => {
  const nativeCandidate={parent_message_id:"boundary-root",messages:[
    {id:"native-user",role:"user",parts:["request"]},
  ]};
  const first={...deliveryTerminal,metadata:{parent_id:"native-user"}};
  const firstUser=deliveryMessage("boundary-first-user",{author:{role:"user"},status:"finished_successfully",
    metadata:{parent_id:first.id}});
  const secondUser=deliveryMessage("boundary-second-user",{author:{role:"user"},status:"finished_successfully",
    metadata:{parent_id:firstUser.id}});
  const hiddenFirstUser={...firstUser,metadata:{...firstUser.metadata,is_visually_hidden_from_conversation:true}};
  const h=await deliveryProjection(request=>{
    const user=request.messages.findLast(m=>m.author?.role==="user"&&
      m.metadata?.is_visually_hidden_from_conversation!==true);
    const terminal={...first,metadata:{parent_id:user.id}};
    const priorUser={...firstUser,metadata:{parent_id:terminal.id}};
    const laterUser={...secondUser,metadata:{parent_id:priorUser.id}};
    return [terminal,priorUser,laterUser,{...priorUser,
      metadata:{...priorUser.metadata,is_visually_hidden_from_conversation:true}}];
  },{nativeCandidate,graphMessages:[first,hiddenFirstUser,secondUser]});
  assert.equal(h.live.state,"unknown");
  assert.equal(h.live.assistant_text,"");
  assert.ok(!h.perUpdate.slice(1).flat().some(e=>e.kind==="item_upsert"));
  assert.equal(h.cold.state,"settled");
  assert.equal(h.cold.assistant_text,"qualified-final");
});

test("native foreign scope removes uncommitted progress beyond observed boundary", async () => {
  const draft={...deliveryTerminal,id:"boundary-terminal",status:"in_progress",end_turn:false};
  const terminal={...deliveryTerminal,id:draft.id};
  const hiddenUser=deliveryMessage("boundary-hidden-user",{author:{role:"user"},status:"finished_successfully",
    metadata:{is_visually_hidden_from_conversation:true,parent_id:draft.id}});
  const commentary=deliveryMessage("boundary-pending-commentary",{channel:"commentary",status:"in_progress",
    end_turn:false,content:{content_type:"text",parts:["beyond the public boundary"]}});
  const thought=deliveryMessage("boundary-pending-thought",{channel:null,status:"in_progress",end_turn:false,
    content:{content_type:"thoughts",thoughts:[{summary:"Beyond",content:"beyond boundary thought"}]}});
  const h=await deliveryProjection(request=>{
    const user=request.messages.findLast(m=>m.author?.role==="user"&&
      m.metadata?.is_visually_hidden_from_conversation!==true);
    const first={...draft,metadata:{parent_id:user.id}};
    const hidden={...hiddenUser,metadata:{...hiddenUser.metadata,parent_id:first.id}};
    const later={...commentary,metadata:{parent_id:hidden.id}};
    const laterThought={...thought,metadata:{parent_id:later.id}};
    const revised={...terminal,metadata:{parent_id:user.id}};
    const visible={...hidden,metadata:{parent_id:first.id}};
    return [first,hidden,later,laterThought,revised,visible];
  });
  const commentaryId=`commentary:${commentary.id}`;
  const thoughtId=`thought:${thought.id}:1`;
  assert.equal(h.live.state,"unknown");
  assert.ok(h.events.some(e=>e.item_id===commentaryId&&e.kind==="item_upsert"&&e.committed===false));
  assert.ok(!h.events.some(e=>e.item_id===commentaryId&&e.kind==="item_upsert"&&e.committed===true));
  assert.ok(h.events.some(e=>e.item_id===commentaryId&&e.kind==="item_remove"));
  assert.ok(h.events.some(e=>e.item_id===thoughtId&&e.kind==="item_upsert"&&e.committed===false&&e.streamable===false));
  assert.ok(!h.events.some(e=>e.item_id===thoughtId&&e.kind==="item_upsert"&&e.committed===true));
  assert.ok(h.events.some(e=>e.item_id===thoughtId&&e.kind==="item_remove"));
  assert.ok(!h.live.items.some(i=>i.id===commentaryId||i.id===thoughtId));
});

test("native callback ignores flagged input envelopes and qualifies startup from server user echo", async () => {
  const startup=deliveryMessage("flagged-startup",{author:{role:"system"},channel:null,
    status:"finished_successfully",end_turn:false,metadata:{is_visually_hidden_from_conversation:true}});
  const accepted=await deliveryProjection(request=>{
    const user=request.messages.findLast(m=>m.author?.role==="user"&&
      m.metadata?.is_visually_hidden_from_conversation!==true);
    const echo={...user,status:"finished_successfully"};
    const eventUpdate={type:"message",message:{...echo,metadata:{parent_id:"aaa2-root"}},isInputMessage:true};
    const callbackUpdate={type:"message",message:{...echo,metadata:{parent_id:"aaa2-root"}},isInputMessage:true};
    const end={...deliveryTerminal,metadata:{parent_id:user.id}};
    return [startup,{callbackEnvelope:{message:eventUpdate.message,event:{update:eventUpdate,isInputMessage:true},update:callbackUpdate}},echo,end];
  });
  assert.equal(accepted.live.state,"settled");
  assert.equal(accepted.live.assistant_text,"qualified-final");

  const suppressed=await deliveryProjection(request=>{
    const user=request.messages.findLast(m=>m.author?.role==="user"&&
      m.metadata?.is_visually_hidden_from_conversation!==true);
    const unknown=deliveryMessage("unknown-input-record",{channel:"final",status:"in_progress",end_turn:false,
      content:{content_type:"text",parts:["must not leak"]}});
    const eventUpdate={type:"message",message:unknown,isInputMessage:true};
    const callbackUpdate={type:"message",message:unknown,isInputMessage:true};
    const end={...deliveryTerminal,metadata:{parent_id:user.id}};
    return [{callbackEnvelope:{message:unknown,event:{update:eventUpdate,isInputMessage:true},update:callbackUpdate}},end];
  });
  assert.equal(suppressed.live.state,"settled");
  assert.equal(suppressed.live.assistant_text,"qualified-final");
  assert.ok(!suppressed.events.some(e=>e.text?.includes("must not leak")));
});

for (const route of ["fresh", "project", "continuation"]) {
  test(`Responses stream accepts ${route} AppHost input and ordered thinking updates`, async () => {
    const chat = "wire-chat";
    const continuation = route === "continuation";
    const project = route === "fresh" ? null : "project-a";
    const graphPath = `GET /backend-api/conversation/${chat}`;
    const pickerPath = `GET ${project ? b3ModelsProject : b3ModelsPersonal}`;
    const family = "gpt-5-6", model = `${family}-thinking`;
    const catalog = {models:[{slug:model,reasoning_type:"reasoning"}],versions:[
      {intelligence_presets:[{lane:"thinking",model_slug:model,thinking_effort:"standard"}]},
    ]};
    const serverRoot = "3831f7cc-301e-4a02-91e4-89e71d72075d";
    let enterGate, ready;
    const gate = new Promise(resolve => { enterGate = resolve; });
    const started = new Promise(resolve => { ready = resolve; });
    const env = createB3Env({
      apiMap: continuation ? {[graphPath]:{status:200,body:b3Graph({chat,project,model,effort:"standard"})}}
        : {[pickerPath]:{status:200,body:catalog}},
      admissionBehavior(event, ack) { enterGate({event,ack}); },
      completionBehavior(args) { ready(args); return {streamRequestId:"original"}; },
    });
    const pending = env.driver.sendMessage({lane_id:"wire-lane", chat_id:continuation ? chat : null,
      push_events:true, model:family, reasoning_effort:"medium", project_id:project, expected_account_id:"account-a",
      native_candidate:{parent_message_id:continuation ? "a" : "submitted-root",
        messages:[{id:"wire-user",role:"user",parts:["prompt"]}]}});
    const {event,ack} = await gate;
    assert.equal(env.startCalls.length,0);
    assert.equal(env.driver.acknowledgeAdmission(event.lane_id,"wrong-token"),false);
    assert.equal(ack(),true);
    assert.equal(ack(),false);
    const callback = await started;
    const {request} = callback;
    assert.equal(request.model,model);
    assert.equal(request.thinking_effort,"standard");
    assert.equal(request.parent_message_id,continuation ? "a" : "submitted-root");
    assert.equal(request.gizmo_id,project ?? undefined);
    const deliver = (message, isInputMessage = false) => {
      const update = {type:"message",conversationId:chat,message};
      callback.onDecodedEvent({isInputMessage,update});
      callback.onUpdate(update);
    };
    const hiddenSystem = (id, metadata = {}) => deliveryMessage(id, {author:{role:"system"},channel:null,
      end_turn:false,metadata:{is_visually_hidden_from_conversation:true,...metadata}});
    if (!continuation) deliver(hiddenSystem("startup"));
    const input = {...request.messages[0], status:"in_progress", metadata:{parent_id:
      continuation ? request.parent_message_id : route === "project" ? serverRoot : "client-created-root"}};
    if (route === "fresh") callback.onDecodedEvent({isInputMessage:true,payload:{conversation_id:chat,message:input}});
    else if (continuation) callback.onUpdate({type:"message",conversationId:chat,message:input,isInputMessage:true});
    else deliver(input,true);
    deliver({...request.messages[0], status:"finished_successfully"});
    if (project) deliver(hiddenSystem("project-context",{parent_id:"",parentId:null}));
    const thought = deliveryMessage("wire-thought", {channel:"analysis",status:"in_progress",
      metadata:{parent_id:project ? "project-context" : input.id},content:{content_type:"thoughts",thoughts:[{summary:"Checking"}]}});
    deliver(thought);
    const thoughtContent = summary => ({content_type:"thoughts",thoughts:[{summary}]});
    deliver({...thought,content:thoughtContent("Checking result")});
    deliver({...thought,status:"finished_successfully",content:thoughtContent("Checking result")});
    const recap = deliveryMessage("wire-recap", {channel:"analysis",metadata:{parentId:thought.id},
      content:{content_type:"reasoning_recap",content:"Checked"}});
    deliver(recap);
    deliver(hiddenSystem("wire-fragment",{parent_id:recap.id,is_message_fragment:true,merged_message_id:recap.id}));
    const draft = deliveryMessage("wire-answer", {status:"in_progress",metadata:{parent_id:"wire-fragment"},
      content:{content_type:"text",parts:["Answer"]}});
    deliver(draft);
    const final = {...draft,status:"finished_successfully",end_turn:true,metadata:{parentId:""},
      content:{content_type:"text",parts:["Answer complete"]}};
    deliver(final);
    const sends = env.streamUpdates.filter(e=>e.kind==="item_upsert");
    callback.onComplete({reason:"done"});
    const result = await pending;
    assert.deepEqual(sends.filter(e=>e.item_kind==="reasoning_summary" && e.streamable).map(e=>[e.text,e.committed]),
      [["Checking result",false],["Checking result",true]]);
    assert.deepEqual(sends.filter(e=>e.item_id==="answer:wire-answer").map(e=>[e.text,e.committed]),[["Answer",false],["Answer complete",true]]);
    assert.ok(sends.some(e=>e.item_id==="recap:wire-recap" && e.text==="Checked"));
    assert.equal(result.state,"settled",result.detail);
    assert.equal(result.assistant_text,"Answer complete");
    assert.equal(result.message_id,final.id);
    assert.equal(result.parent_message_id,request.parent_message_id);
    assert.equal(env.startCalls.length,1);
    assertB3Requests(env,[continuation ? graphPath : pickerPath]);
  });
}

test("Responses fresh project identity recovers and continues across a server root replacement", async () => {
  const chat = "root-replacement-chat", project = "project-a", account = "account-a";
  const clientParent = "9c734ce7-2bb0-47c0-a1b5-769e6425cb29";
  const serverRoot = "3831f7cc-301e-4a02-91e4-89e71d72075d";
  const graphPath = `GET /backend-api/conversation/${chat}`;
  const statusPath = `${graphPath}/stream_status`;
  const pickerPath = `GET ${b3ModelsProject}`;
  const selection = {model:"fixture", reasoning_effort:"medium"};

  for (const fresh of [true, false]) {
    const graph = b3Graph({chat, project, effort:"standard"});
    graph.current_node = clientParent;
    graph.mapping[clientParent] = {...graph.mapping.a, message:{...graph.mapping.a.message,id:clientParent}};
    delete graph.mapping.a;
    const env = createB3Env({apiMap:{
      [graphPath]:{status:200,body:graph},
      [pickerPath]:{status:200,body:stage2Catalog},
    }, completionBehavior(callback) {
      const echo = {...callback.request.messages[0], status:"in_progress",
        metadata:{parent_id:fresh ? serverRoot : clientParent}};
      callback.onUpdate({type:"message",conversationId:chat,message:echo,isInputMessage:true});
      callback.onUpdate({type:"message",conversationId:chat,message:deliveryTerminal});
      callback.onComplete({reason:"done"});
      return {streamRequestId:"original"};
    }});
    const original = await env.driver.sendMessage({lane_id:"original", chat_id:fresh ? null : chat,
      project_id:project, expected_account_id:account, ...selection, wait_ms:1000,
      native_candidate:{parent_message_id:clientParent,messages:[{id:"original-user",role:"user",parts:["prompt"]}]}});
    const {request} = env.startCalls[0];
    assert.equal(request.parent_message_id,clientParent);
    const admitted = env.identityUpdates.find(e=>e.kind==="admission").identity;
    assert.equal(admitted.parent_message_id,clientParent);
    assert.equal(admitted.chat_id,fresh ? null : chat);
    assert.equal(original.state,"settled",original.detail);
    assert.equal(original.parent_message_id,clientParent);
    assert.equal(original.remote_head,undefined);
    assertB3Requests(env,[fresh ? pickerPath : graphPath]);

    const user = request.messages[0];
    const answer = {...deliveryTerminal, metadata:{model_slug:request.model, thinking_effort:request.thinking_effort}};
    const coldGraph = {conversation_id:chat,gizmo_id:project,current_node:answer.id,mapping:{
      [serverRoot]:{parent:null,message:null},
      [user.id]:{parent:serverRoot,message:{...user,status:"finished_successfully"}},
      [answer.id]:{parent:user.id,message:answer},
    }};
    const cold = createB3Env({apiMap:{
      [statusPath]:{status:200,body:{status:"IDLE"}},
      [graphPath]:{status:200,body:coldGraph},
    }});
    const recovered = await cold.driver.observeChat(original);
    assert.equal(recovered.state,fresh ? "settled" : "unknown",JSON.stringify(recovered));
    assert.equal(cold.startCalls.length,0);
    if (fresh) {
      for (const key of ["lane_id","chat_id","account_id","project_id","user_message_id","parent_message_id","fresh_chat","message_id","assistant_text"])
        assert.equal(recovered[key],original[key],key);
      assert.equal(recovered.remote_head,answer.id);
    } else {
      assert.equal(recovered.error,"response_pending_unknown");
    }

    // Responses falls back to the original user and parent when no head was returned.
    const successor = await cold.driver.sendMessage({lane_id:"successor",chat_id:original.chat_id,
      expected_account_id:original.account_id,project_id:original.project_id,...selection,wait_ms:1000,
      native_candidate:{parent_message_id:original.user_message_id,previous_origin:original,
        messages:[{id:"next-user",role:"user",parts:["continue"]}]}});
    assert.equal(successor.state,fresh ? "settled" : "rejected",JSON.stringify(successor));
    assert.equal(cold.nativeAttempts.length,fresh ? 1 : 0);
    assert.equal(cold.startCalls.length,fresh ? 1 : 0);
    if (fresh) {
      const next = cold.startCalls[0].request;
      assert.equal(next.parent_message_id,answer.id);
      assert.equal(next.model,request.model);
      assert.equal(next.thinking_effort,request.thinking_effort);
    } else {
      assert.equal(successor.error,"native_reconciliation_required");
      assert.equal(successor.executed,false);
    }
    assertB3Requests(cold,[statusPath,graphPath,graphPath]);
  }
});

test("Responses fresh server-root recovery fences unrelated pre-anchor messages and successors", async () => {
  const chat = "fresh-root-chat", project = "project-a";
  const graphPath = `GET /backend-api/conversation/${chat}`, statusPath = `${graphPath}/stream_status`;
  const user = deliveryMessage("submitted-user", {author:{role:"user"}});
  const cases = [
    ["user", false, "client-root"],
    ["assistant", true, "client-root"],
    ["system", false, "client-root"],
    ["system", true, "server-root"],
  ];
  for (const [role, hidden, parent] of cases) {
    const origin = {lane_id:"original",chat_id:chat,project_id:project,account_id:"account-a",
      user_message_id:user.id,parent_message_id:parent,fresh_chat:true};
    const unrelated = deliveryMessage("unrelated", {author:{role},channel:null,
      metadata:{is_visually_hidden_from_conversation:hidden}});
    const graph = {conversation_id:chat,gizmo_id:project,current_node:deliveryTerminal.id,mapping:{
      "server-root":{parent:null,message:null},
      [unrelated.id]:{parent:"server-root",message:unrelated},
      [user.id]:{parent:unrelated.id,message:user},
      [deliveryTerminal.id]:{parent:user.id,message:deliveryTerminal},
    }};
    const cold = createB3Env({apiMap:{
      [statusPath]:{status:200,body:{status:"IDLE"}},
      [graphPath]:{status:200,body:graph},
    }});
    const recovered = await cold.driver.observeChat(origin);
    const successor = await cold.driver.sendMessage({lane_id:"successor",chat_id:chat,project_id:project,
      expected_account_id:origin.account_id,model:"fixture-thinking",reasoning_effort:"medium",wait_ms:1000,
      native_candidate:{parent_message_id:user.id,previous_origin:origin,
        messages:[{id:"next-user",role:"user",parts:["continue"]}]}});
    assert.deepEqual([recovered.state,successor.state],["unknown","rejected"],`${role} hidden=${hidden} parent=${parent}`);
    assert.equal(recovered.error,"response_pending_unknown");
    assert.equal(successor.error,"native_reconciliation_required");
    assert.equal(successor.executed,false);
    assert.equal(cold.nativeAttempts.length,0);
    assertB3Requests(cold,[statusPath,graphPath,graphPath]);
    if (role === "system" && parent === "client-root") {
      unrelated.metadata.is_visually_hidden_from_conversation = true;
      assert.equal((await cold.driver.observeChat(origin)).state,"settled");
    }
  }
  // Valid submitted hidden developer / hidden user preambles recover cleanly both when P is retained and when R replaces P.
  for (const [role, parent] of [["developer","server-root"],["user","server-root"],["developer","client-root"],["user","client-root"]]) {
    const origin = {lane_id:"original",chat_id:chat,project_id:project,account_id:"account-a",
      user_message_id:user.id,parent_message_id:parent,fresh_chat:true};
    const preamble = deliveryMessage("preamble", {author:{role},channel:null,
      metadata:{is_visually_hidden_from_conversation:true}});
    const graph = {conversation_id:chat,gizmo_id:project,current_node:deliveryTerminal.id,mapping:{
      "server-root":{parent:null,message:null},
      [preamble.id]:{parent:"server-root",message:preamble},
      [user.id]:{parent:preamble.id,message:user},
      [deliveryTerminal.id]:{parent:user.id,message:deliveryTerminal},
    }};
    const cold = createB3Env({apiMap:{
      [statusPath]:{status:200,body:{status:"IDLE"}},
      [graphPath]:{status:200,body:graph},
    }});
    assert.equal((await cold.driver.observeChat(origin)).state,"settled",`${role} parent=${parent}`);
  }
});

test("completion diagnostics distinguish malformed items from genuine scope and outcome uncertainty", async () => {
  const marker="fixture-private-marker";
  const incomplete={...deliveryTerminal,status:"in_progress",end_turn:false};
  const later=deliveryMessage("later",{author:{role:"user"},channel:null,end_turn:false});
  const hidden=deliveryMessage("startup",{author:{role:"system"},channel:null,end_turn:false,
    metadata:{is_visually_hidden_from_conversation:true}});
  const cases=[
    ["non_done",[deliveryTerminal],marker],
    ["contradicted:foreign_user",[incomplete,later]],
    ["contradicted:submitted_role",request=>[{...request.messages[0],author:{role:"assistant"}},deliveryTerminal]],
    ["contradicted:submitted_incomplete",request=>[{...request.messages[0],status:"in_progress"},deliveryTerminal]],
    ["contradicted:submitted_visibility",request=>[{...request.messages[0],metadata:{is_visually_hidden_from_conversation:true}},deliveryTerminal]],
  ];
  for(const [tag,updates,reason] of cases){
    const h=await deliveryProjection(updates,{reason,graphMessages:[]});
    assert.equal(h.live.state,"unknown",tag);assert.equal(h.live.error,"completion_outcome_unknown",tag);
    assert.equal(h.live.detail,`native completion lacks authoritative terminal evidence (${tag})`);
    assert.ok(!h.live.detail.includes(marker));assert.equal(h.live.assistant_text,"");
    if(tag!=="non_done") assert.ok(!h.events.some(e=>e.item_kind==="answer"&&e.committed));
  }
  for(const updates of [[],[hidden],[incomplete]]){
    const h=await deliveryProjection(updates,{graphMessages:[]});
    assert.equal(h.live.state,"settled");assert.equal(h.live.output_unavailable,true);assert.equal(h.live.assistant_text,"");
    assert.equal(h.cold.state,"unknown");
    if(updates[0]===incomplete) assert.equal(h.live.items[0].kind,"partial_answer");
  }
  for(const metadata of [{parent_id:marker,parentId:"different"},{parent_id:deliveryTerminal.id}]){
    const h=await deliveryProjection([{...deliveryTerminal,metadata}],{graphMessages:[]});
    assertLiveOutput(h,"qualified-final",deliveryTerminal.id);
    assert.ok(!JSON.stringify(h.live).includes(marker));assert.equal(h.cold.state,"unknown");
  }
});

test("native trailing hidden developer input and hidden system echo anchor the first response and fragment validation", async () => {
  const nativeCandidate={parent_message_id:"trailing-root",messages:[
    {id:"trailing-user",role:"user",parts:["request"]},
    {id:"trailing-developer",role:"developer",one_turn:true,parts:["private context"]},
  ]};
  const h=await deliveryProjection(request=>{
    const [user,developer]=request.messages;
    const userEcho={...user,status:"finished_successfully"};
    const developerEcho={...developer,author:{role:"system"},status:"finished_successfully",
      metadata:{...developer.metadata,parent_id:user.id}};
    const end={...deliveryTerminal,metadata:{parent_id:developer.id}};
    return [userEcho,developerEcho,end];
  },{nativeCandidate});
  assert.equal(h.live.state,"settled");
  assert.equal(h.live.assistant_text,"qualified-final");

  const matchingFragment=await deliveryProjection(request=>{
    const [user,developer]=request.messages;
    const userEcho={...user,status:"finished_successfully"};
    const developerEcho={...developer,author:{role:"system"},status:"finished_successfully",
      metadata:{...developer.metadata,parent_id:user.id}};
    const frag=deliveryMessage("trailing-frag-ok",{channel:null,end_turn:false,
      metadata:{parent_id:developer.id,is_message_fragment:true,merged_message_id:developer.id,
        is_visually_hidden_from_conversation:true}});
    const end={...deliveryTerminal,metadata:{parent_id:frag.id}};
    return [userEcho,developerEcho,frag,end];
  },{nativeCandidate});
  assert.equal(matchingFragment.live.state,"settled");
  assert.equal(matchingFragment.live.assistant_text,"qualified-final");

  // Real multi-fragment turns point merged_message_id at a merged container
  // rather than the fragment's immediate linear parent; keep linear fragments
  // settled while still failing closed when a fragment revision reparents.
  const mergedContainerFragment=await deliveryProjection(request=>{
    const [user,developer]=request.messages;
    const userEcho={...user,status:"finished_successfully"};
    const developerEcho={...developer,author:{role:"system"},status:"finished_successfully",
      metadata:{...developer.metadata,parent_id:user.id}};
    const frag=deliveryMessage("trailing-frag-merged",{channel:null,end_turn:false,
      metadata:{parent_id:developer.id,is_message_fragment:true,merged_message_id:"merged-container-id",
        is_visually_hidden_from_conversation:true}});
    const end={...deliveryTerminal,metadata:{parent_id:frag.id}};
    return [userEcho,developerEcho,frag,end];
  },{nativeCandidate});
  assert.equal(mergedContainerFragment.live.state,"settled");
  assert.equal(mergedContainerFragment.live.assistant_text,"qualified-final");

  // Multi-step MCP turn with intermediate in_progress commentary, tool error,
  // and final end_turn:true answer settles cleanly without false inconsistent_slice.
  const multiStepMcp=await deliveryProjection(request=>{
    const [user]=request.messages;
    const comm=deliveryMessage("mcp-commentary",{channel:"commentary",status:"in_progress",end_turn:false,
      content:{content_type:"text",parts:["Running TermuxShell..."]}});
    const tool=deliveryMessage("mcp-tool",{author:{role:"tool"},channel:"commentary",status:"in_progress",end_turn:false,
      metadata:{is_error:true}});
    const end={...deliveryTerminal,metadata:{parent_id:tool.id}};
    return [{...user,status:"finished_successfully"},comm,tool,end];
  },{nativeCandidate});
  assert.equal(multiStepMcp.live.state,"settled");
  assert.equal(multiStepMcp.live.assistant_text,"qualified-final");

  // Continuation whose transient hidden intermediate parent_message_id was pruned
  // by ChatGPT still continues cleanly via unique user_message_id on selected branch.
  const chat="pruned-parent-chat",project="project-a";
  const graphPath=`GET /backend-api/conversation/${chat}`;
  const u1=deliveryMessage("u1",{author:{role:"user"},content:{content_type:"text",parts:["turn1"]}});
  const a1={...deliveryTerminal,id:"a1",content:{content_type:"text",parts:["ans1"]}};
  const u2=deliveryMessage("u2",{author:{role:"user"},content:{content_type:"text",parts:["turn2"]}});
  const a2={...deliveryTerminal,id:"a2",content:{content_type:"text",parts:["ans2"]}};
  const prunedEnv=createB3Env({apiMap:{
    [graphPath]:{status:200,body:{conversation_id:chat,gizmo_id:project,current_node:a2.id,mapping:{
      "server-root":{parent:null,message:null},
      [u1.id]:{parent:"server-root",message:u1},
      [a1.id]:{parent:u1.id,message:a1},
      [u2.id]:{parent:a1.id,message:u2},
      [a2.id]:{parent:u2.id,message:a2},
    }}},
  }});
  const nextRes=await prunedEnv.driver.sendMessage({lane_id:"cont-after-pruned",chat_id:chat,project_id:project,
    expected_account_id:"account-a",model:"fixture-thinking",reasoning_effort:"medium",wait_ms:1000,
    native_candidate:{parent_message_id:u2.id,previous_origin:{chat_id:chat,project_id:project,account_id:"account-a",
      user_message_id:u2.id,parent_message_id:"pruned-hidden-node",fresh_chat:false},
      messages:[{id:"u3",role:"user",parts:["turn3"]}]}});
  assert.equal(nextRes.state,"settled",JSON.stringify(nextRes));
});

test("status exposes picker-proven supported_efforts matching selectModel", async () => {
  const catalog = {
    models: [
      { slug: "gpt-6-2", title: "GPT-6.2", reasoning_type: "auto" },
      { slug: "gpt-6-2-instant", title: "GPT-6.2", reasoning_type: "none" },
      { slug: "gpt-6-2-thinking", title: "GPT-6.2", reasoning_type: "reasoning", default_thinking_effort: "extended" },
      { slug: "gpt-6-pro", title: "GPT-6 Pro", reasoning_type: "pro", configurable_thinking_effort: true,
        default_thinking_effort: "max", thinking_efforts: [{ thinking_effort: "extended" }, { thinking_effort: "max" }] },
    ],
    versions: [
      {
        id: "latest",
        intelligence_presets: [
          { lane: "instant", model_slug: "gpt-6-2-instant", preset_type: "available" },
          { lane: "thinking", model_slug: "gpt-6-2-thinking", thinking_effort: "standard", preset_type: "available" },
          { lane: "thinking", model_slug: "gpt-6-2-thinking", thinking_effort: "extended", preset_type: "available" },
          { lane: "thinking", model_slug: "gpt-6-2-thinking", thinking_effort: "max", preset_type: "available" },
        ],
      },
    ],
  };
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { id: "user-1", account_id: "account-a" } },
      [`GET /backend-api${b3ModelsPersonal.replace("/backend-api", "")}`]: { status: 200, body: catalog },
    },
  });
  const st = await env.driver.status();
  assert.equal(st.state, "ok");
  const bySlug = Object.fromEntries(JSON.parse(JSON.stringify(st.models)).map((m) => [m.slug, m]));
  assert.deepEqual(bySlug["gpt-6-2"].supported_efforts, ["none", "medium", "high", "max"]);
  assert.equal(bySlug["gpt-6-2"].default_effort, "high");
  assert.deepEqual(bySlug["gpt-6-2-thinking"].supported_efforts, ["none", "medium", "high", "max"]);
  assert.deepEqual(bySlug["gpt-6-pro"].supported_efforts, ["high", "max"]);
  assert.equal(bySlug["gpt-6-pro"].default_effort, "max");
});

test("native revoked provisional terminal preserves subsequent answer in live settlement and recovery", async () => {
  const firstProvisional=deliveryMessage("revoked-first",{channel:"final",status:"finished_successfully",
    end_turn:true,content:{content_type:"text",parts:["First part."]}});
  const secondFinal=deliveryMessage("revoked-second",{channel:"final",status:"finished_successfully",
    end_turn:true,content:{content_type:"text",parts:["Second part."]}});
  const firstRevoked={...firstProvisional,end_turn:undefined};
  for (const preserveText of [false,true]) {
    const h=await deliveryProjection(request=>{
      const user=request.messages.at(-1);
      const s1={...firstProvisional,metadata:{parent_id:user.id}};
      const s2={...secondFinal,metadata:{parent_id:s1.id}};
      const s1Rev={...firstRevoked,metadata:{parent_id:user.id}};
      return [s1,s2,s1Rev];
    },{preserveText,graphMessages:[firstRevoked,secondFinal]});
    assertDeliveryOutput(h,"First part.\n\nSecond part.",secondFinal.id);
  }
});

test("native contradictory optional parent keys are not authoritative scope", async () => {
  const h=await deliveryProjection(request=>{
    const user=request.messages.at(-1);
    const echo={...user,status:"finished_successfully"};
    const end={...deliveryTerminal,metadata:{parent_id:user.id,parentId:"different-parent"}};
    return [echo,end];
  });
  assertLiveOutput(h,"qualified-final",deliveryTerminal.id);
  assert.ok(!JSON.stringify(h.events).includes("different-parent"));
});

test("native recovery rejects an unauthenticated hidden system node before the saved user anchor", async () => {
  const hidden=deliveryMessage("unauthenticated-before-anchor",{author:{role:"system"},channel:null,
    status:"finished_successfully",end_turn:false,metadata:{is_visually_hidden_from_conversation:true}});
  const anchor=deliveryMessage("recovery-user",{author:{role:"user"},status:"finished_successfully",
    content:{content_type:"text",parts:["request"]}});
  const end=deliveryMessage("recovery-after-anchor",{channel:"final",status:"finished_successfully",
    end_turn:true,content:{content_type:"text",parts:["qualified-final"]}});
  const buildMapping=(includeHidden)=>({
    "recovery-root":{id:"recovery-root",parent:null,message:null},
    ...(includeHidden?{[hidden.id]:{id:hidden.id,parent:"recovery-root",message:hidden}}:{}),
    [anchor.id]:{id:anchor.id,parent:includeHidden?hidden.id:"recovery-root",message:anchor},
    [end.id]:{id:end.id,parent:anchor.id,message:end},
  });
  let mapping=buildMapping(true);
  assert.equal(mapping[hidden.id].parent,"recovery-root");
  assert.equal(mapping[anchor.id].parent,hidden.id);
  assert.equal(mapping[end.id].parent,anchor.id);
  const { driver }=createMockEnv({electron:true,nativeAccount:{id:"acc-1",userId:"u-1"},apiMap:{
    "GET /backend-api/conversation/chat-pre-hidden/stream_status":{status:200,body:{status:"COMPLETE"}},
    "GET /backend-api/conversation/chat-pre-hidden":{status:200,body:()=>({
      conversation_id:"chat-pre-hidden",gizmo_id:null,current_node:end.id,mapping,
    })},
  }});
  const query={lane_id:"lane-pre-hidden",chat_id:"chat-pre-hidden",account_id:"acc-1",project_id:null,
    user_message_id:anchor.id,parent_message_id:"recovery-root"};
  const rejected=await driver.observeChat(query);
  assert.equal(rejected.state,"unknown");
  assert.equal(rejected.error,"response_pending_unknown");

  mapping=buildMapping(false);
  assert.equal(mapping[anchor.id].parent,"recovery-root");
  assert.equal(mapping[end.id].parent,anchor.id);
  const control=await driver.observeChat(query);
  assert.equal(control.state,"settled");
  assert.equal(control.assistant_text,"qualified-final");
  assert.equal(control.message_id,end.id);
});

test("native Core echoes a submitted developer as hidden system input", async () => {
  const nativeCandidate={parent_message_id:"core-parent",messages:[
    {id:"core-developer",role:"developer",parts:["private developer prelude"]},
    {id:"core-context",role:"user",hidden:true,parts:["private context"]},
    {id:"core-user",role:"user",parts:["original request"]},
  ]};
  const startup=deliveryMessage("core-startup", {author:{role:"system"},channel:null,
    end_turn:null,metadata:{is_visually_hidden_from_conversation:true}});
  const outputContext={...startup,id:"core-output-context",metadata:{
    ...startup.metadata,parent_id:"core-user"}};
  const final={...deliveryTerminal,metadata:{parent_id:outputContext.id}};
  const updates=(request, hidden=true) => {
    const [developer,context,user]=request.messages;
    return [startup,{...developer,author:{role:"system"},status:"finished_successfully",
      metadata:{...developer.metadata,is_visually_hidden_from_conversation:hidden}},
    {...context,status:"finished_successfully"},{...user,status:"finished_successfully"},
    outputContext,final];
  };
  for (const preserveText of [false,true]) {
    const h=await deliveryProjection(updates,{nativeCandidate,preserveText,graphMessages:[outputContext,final]});
    assertDeliveryOutput(h,"qualified-final",final.id);
    assert.ok(!h.events.some(e=>e.text?.includes("private developer prelude")));
    const wrong=await deliveryProjection(request=>updates(request,false),{nativeCandidate,preserveText,graphMessages:[]});
    assert.equal(wrong.live.state,"unknown");
    assert.ok(!wrong.events.some(e=>e.item_kind==="answer"&&e.committed));
  }
});

// Actual Page Driver producer fixture. The Rust consumer feeds these exact
// binding envelopes through its real CDP lane and admission exchange.
test("A5 native callback fixture for official Responses consumer", async () => {
  const external=process.env.TERMUX_TEST_A5_SEND;
  const input=external?JSON.parse(external):null;
  const modes=input?[input.mode]:["normal","final","revised","uninterrupted","late-partial","interrupted-final","empty","partial","exact","stopped","policy","unknown","conflict","progress-committed","progress-mutable","progress-missing-status","review-inline-committed","review-inline-mutable","review-inline-missing","review-inline-currency","review-inline-wholly-held","review-inline-revision","review-inline-answer","r2-phase-held","r2-phase-visible","r2-order","r2-withdraw","r3-explicit-visible","r3-explicit-equal","r3-explicit-revision","r3-explicit-hint","r3-explicit-hint-final","r3-explicit-committed-phase","w2-active-append","w2-active-incompatible","w2-active-same-prefix","w2-active-held","w2-overbound-reappear","w2-overbound-terminal"];
  for (const mode of modes) {
    const exact=input?.params.preserve_text===true||mode==="exact";
    const chat="chat-native-1", account=input?.params.expected_account_id || "acct-native-1";
    const inlineText=mode==="review-inline-currency"?"Checking: $5":mode==="review-inline-wholly-held"?"`fixture`":"Checking the `fixture`";
    const reads=[];
    const apiMap={"GET /backend-api/me":{status:200,body:{account_id:account}}};
    const origin=input?.params.native_candidate?.previous_origin;
    if(input?.params.chat_id) {
      assert.equal(input.params.chat_id,chat);
      assert.ok(origin);
      const root=origin.parent_message_id,user=origin.user_message_id,head="committed-fixture-head";
      apiMap[`GET /backend-api/conversation/${chat}`]={status:200,body:{conversation_id:chat,gizmo_id:null,current_node:head,mapping:{
        [root]:{id:root,parent:null,message:null},
        [user]:{id:user,parent:root,message:deliveryMessage(user,{author:{role:"user"},channel:null})},
        [head]:{id:head,parent:user,message:deliveryMessage(head,{status:undefined,end_turn:undefined,content:{content_type:"text",parts:[""]}})},
      }}};
    }
    if (mode === "ack-cooldown") {
      apiMap["GET /backend-api/conversation/a5-cooldown"]={status:429,headers:{"Retry-After":"60"},body:{error:"fixture"}};
      const env=createMockEnv({apiMap,admissionBehavior(event,ack){
        void (async()=>{
          assert.equal((await env.driver.readChat({chat_id:"a5-cooldown"})).error,"backend_http_429");
          assert.equal(ack(),false);
        })();
      }});
      const result=await env.driver.sendMessage(input.params);
      assert.equal(result.state,"rejected");
      assert.equal(result.executed,false);
      assert.equal(result.retry_after,"60");
      assert.equal(env.startCalls.length,0);
      console.log("A5_STREAM_RESULT="+Buffer.from(JSON.stringify({result,identity:env.identityUpdates,events:env.streamUpdates,sends:0})).toString("hex"));
      continue;
    }
    const env=createMockEnv({apiMap,
      afterBackendCall:url=>reads.push(url),completionBehavior(a){
        const pair=message=>{const update={type:"message",conversationId:chat,message};a.onDecodedEvent({update});a.onUpdate(update);};
        const independent=message=>a.onUpdate({type:"message",conversationId:chat,message});
        a.onEarlyStreamHandoff(chat);
        if (["normal","final","revised"].includes(mode)) {
          pair(deliveryMessage("summary",{content:{content_type:"thoughts",thoughts:[{summary:"VISIBLE_FIXTURE_SUMMARY",finished:true}]}}));
          pair(deliveryMessage("draft",{status:"in_progress",end_turn:false,content:{content_type:"text",parts:["VISIBLE_FIXTURE_DRAFT"]}}));
          pair(deliveryMessage("tool-call",{recipient:"TermuxFixture.no_effect",metadata:{chatgpt_sdk:{}},content:{content_type:"text",parts:["FIXTURE_PRIVATE_TOOL_ARGUMENT"]}}));
          independent(deliveryMessage("tool-result",{author:{role:"tool",name:"TermuxFixture.no_effect"},metadata:{chatgpt_sdk:{},tool_response_metadata:{call_tool_result:{isError:true}}},content:{content_type:"text",parts:["FIXTURE_PRIVATE_TOOL_RESULT"]}}));
          pair(deliveryMessage("progress-a",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["LATE_PUBLIC_PROGRESS"]}}));
          independent(deliveryMessage("progress-b",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["LATE_PUBLIC_PROGRESS"]}}));
          pair(deliveryMessage(undefined,{content:{content_type:"text",parts:["FIXTURE_MALFORMED_PRIVATE"]}}));
          pair(deliveryMessage("hidden",{channel:"analysis",metadata:{is_visually_hidden_from_conversation:true},content:{content_type:"text",parts:["FIXTURE_PRIVATE_ANALYSIS"]}}));
          pair(deliveryMessage(mode==="revised"?"draft":"final",{end_turn:true,content:{content_type:"text",parts:['VISIBLE_FIXTURE_ANSWER <badge color="success">Ready</badge> `Vec<T>`']}}));
          if(mode!=="final")independent(deliveryMessage("trailing",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["TRAILING_PUBLIC_PROGRESS"]}}));
        } else if (mode.startsWith("w2-active-")) {
          const revisions={
            "w2-active-append":["Initial","Initial again $6"],
            "w2-active-incompatible":["Check `old`","Revised `new`"],
            "w2-active-same-prefix":["Check `old`","Check `new`"],
            "w2-active-held":["Initial","`new`"],
          };
          const [old,changed]=revisions[mode];
          const say=(id,text,status="in_progress")=>deliveryMessage(id,{status,channel:"commentary",end_turn:false,content:{content_type:"text",parts:[text]}});
          pair(say("a",old)); independent(say("b","$5")); pair(say("c","`held`"));
          pair(say("a",changed));
          pair(deliveryMessage("f",{end_turn:true,content:{content_type:"text",parts:["Final"]}}));
          // Same-text real commitments must not replay closed public parts.
          independent(say("a",changed,"finished_successfully"));pair(say("b","$5","finished_successfully"));pair(say("c","`held`","finished_successfully"));
        } else if (mode.startsWith("w2-overbound-")) {
          const answer=(text)=>deliveryMessage("a",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:[text]}});
          pair(answer("Check `old`"));
          independent(deliveryMessage("b",{status:"in_progress",channel:"commentary",end_turn:false,content:{content_type:"text",parts:["$5"]}}));
          pair(answer("x".repeat(1024*1024+1)));pair(answer("x".repeat(1024*1024+2)));
          if(mode==="w2-overbound-reappear")pair(answer("New"));
          pair(deliveryMessage("f",{end_turn:true,content:{content_type:"text",parts:["Final"]}}));
        } else if (mode.startsWith("r3-explicit-")) {
          const answer=(id,text,status="in_progress",end_turn=true)=>deliveryMessage(id,{status,channel:"final",end_turn,content:{content_type:"text",parts:[text]}});
          const a=mode==="r3-explicit-visible"?"First":"$5";
          const b=["r3-explicit-visible","r3-explicit-hint","r3-explicit-hint-final"].includes(mode)?"$6":"$5";
          if(mode==="r3-explicit-committed-phase") {
            pair(answer("a","$5","finished_partial_completion",false));
            independent(answer("b","$6"));
            pair(answer("a","$5","finished_successfully"));
          } else {
            pair(answer("a",a));
            independent(answer("b",b));
            if(mode==="r3-explicit-hint" || mode==="r3-explicit-hint-final") {
              pair(answer("a",a,"in_progress",false));
              independent(answer("a",a,"finished_partial_completion",false));
            } else {
              pair(answer("a",a,"finished_partial_completion",false));
            }
            if(mode==="r3-explicit-revision") {
              pair(answer("b","$6"));
              independent(deliveryMessage("comment",{status:"in_progress",channel:"commentary",end_turn:false,content:{content_type:"text",parts:["Checking `fixture`"]}}));
              pair(answer("b","$6","finished_successfully"));
            } else if(mode==="r3-explicit-hint-final") {
              pair(answer("f","Final","finished_successfully"));
            } else if(mode!=="r3-explicit-hint") {
              pair(answer("b",b,"finished_successfully"));
            }
          }
        } else if (mode.startsWith("r2-phase-")) {
          const first=mode==="r2-phase-held"?"$5":"First";
          pair(deliveryMessage("phase-a",{status:"in_progress",channel:"final",end_turn:true,content:{content_type:"text",parts:[first]}}));
          independent(deliveryMessage("phase-b",{status:"in_progress",channel:"final",end_turn:true,content:{content_type:"text",parts:["$6"]}}));
        } else if (mode === "r2-order") {
          const say=(id,text,status="in_progress",extra={})=>deliveryMessage(id,{status,channel:"commentary",end_turn:false,content:{content_type:"text",parts:[text]},...extra});
          const draft=deliveryMessage("draft",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["Draft"]}});
          pair(draft);
          pair(say("b","$5"));
          independent(say("c","`held`"));
          pair(say("b","$6"));
          pair(say("hidden","FIXTURE_PRIVATE_HIDDEN","in_progress",{metadata:{is_visually_hidden_from_conversation:true}}));
          pair({...draft,status:"finished_successfully"});
          pair(say("c","`held`","finished_successfully"));
          pair(say("b","$6","finished_successfully"));
          pair(say("b","$6"));
          independent(draft);
          pair(say("late","Actual late $7"));
          pair(deliveryMessage("call",{status:"in_progress",recipient:"native tool envelope",channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_ARG"},metadata:{connector_tool_payload:{}}}));
          pair(deliveryMessage("result",{author:{role:"tool"},channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_RESULT"},metadata:{invoked_plugin:{},invoked_resource:{}}}));
          pair(say("late","Actual late $8"));
        } else if (mode === "r2-withdraw") {
          const say=(id,text,status="in_progress",extra={})=>deliveryMessage(id,{status,channel:"commentary",end_turn:false,content:{content_type:"text",parts:[text]},...extra});
          pair(say("a","Check `a`"));
          pair(say("void","<MemoryCite/>"));
          pair(say("c","$5"));
          pair(say("c","FIXTURE_PRIVATE_HIDDEN","in_progress",{metadata:{is_visually_hidden_from_conversation:true}}));
          pair(say("a","Check `a`","finished_successfully"));
          independent(say("b","$5"));
          pair(say("c","$5"));
          pair(say("d","Working"));
          pair(say("b","$5","finished_successfully"));
          pair(say("d","Revised `d`"));
          pair(say("d","FIXTURE_PRIVATE_HIDDEN","in_progress",{metadata:{is_visually_hidden_from_conversation:true}}));
          independent(say("d","Revised `d`"));
          pair(deliveryMessage("final",{end_turn:true,content:{content_type:"text",parts:["Final"]}}));
          independent(say("a","Check `a`"));
          pair(say("b","$5","finished_successfully"));
        } else if (mode.startsWith("review-inline-")) {
          const status=mode.endsWith("committed")?"finished_successfully":mode.endsWith("missing")?undefined:"in_progress";
          const answer=mode==="review-inline-answer";
          const preamble=deliveryMessage("preamble",{status,channel:answer?"final":"commentary",end_turn:answer,content:{content_type:"text",parts:[inlineText]}});
          const call=deliveryMessage("call",{status:"in_progress",recipient:"native tool envelope",channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_ARG"},metadata:{connector_tool_payload:{}}});
          pair(preamble); independent({...preamble}); pair(call);
          pair(deliveryMessage("result",{author:{role:"tool"},channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_RESULT"},metadata:{invoked_plugin:{},invoked_resource:{}}}));
          if(mode==="review-inline-revision")pair({...preamble,content:{content_type:"text",parts:["Revised: $6"]}});
          pair(deliveryMessage("final",{end_turn:true,content:{content_type:"text",parts:["PROBE_FINAL"]}}));
        } else if (mode.startsWith("progress-")) {
          const status=mode==="progress-committed"?"finished_successfully":mode==="progress-mutable"?"in_progress":undefined;
          const preamble=deliveryMessage("preamble",{status,channel:"commentary",end_turn:false,content:{content_type:"text",parts:["PROBE_PUBLIC_PREAMBLE"]}});
          const call=deliveryMessage("call",{status,recipient:"native tool envelope",channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_TOOL_ARGUMENT"},metadata:{connector_tool_payload:{}}});
          pair(preamble); independent({...preamble}); pair(call); independent({...call});
          pair(deliveryMessage("hidden",{status,recipient:"native tool envelope",content:{content_type:"code",text:"FIXTURE_PRIVATE_HIDDEN"},metadata:{connector_tool_payload:{},is_visually_hidden_from_conversation:true}}));
          pair(deliveryMessage("result",{author:{role:"tool"},channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_TOOL_RESULT"},metadata:{invoked_plugin:{},invoked_resource:{}}}));
          pair(deliveryMessage("final",{end_turn:true,content:{content_type:"text",parts:["PROBE_FINAL"]}}));
        } else if (mode==="uninterrupted") {
          pair(deliveryMessage("single",{status:"in_progress",end_turn:false,content:{content_type:"text",parts:["SINGLE_SOURCE_BEGIN"]}}));
          pair(deliveryMessage("single",{status:"in_progress",end_turn:false,content:{content_type:"text",parts:["SINGLE_SOURCE_BEGIN END"]}}));
          pair(deliveryMessage("single",{end_turn:true,content:{content_type:"text",parts:["SINGLE_SOURCE_BEGIN END"]}}));
        } else if (mode==="late-partial" || mode==="interrupted-final") {
          pair(deliveryMessage("late-a",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["Draft"]}}));
          pair(deliveryMessage("late-t",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["Working"]}}));
          pair(deliveryMessage(mode==="late-partial"?"late-b":"late-a",{end_turn:true,content:{content_type:"text",parts:[mode==="late-partial"?"Final":"Draft"]}}));
        } else if (mode==="partial") {
          pair(deliveryMessage("partial",{status:"finished_partial_completion",end_turn:false,content:{content_type:"text",parts:["PARTIAL_ONLY"]}}));
        } else if (mode==="exact") {
          pair(deliveryMessage("draft",{status:"in_progress",end_turn:false,content:{content_type:"text",parts:["DRAFT_NOT_EXACT"]}}));
          pair(deliveryMessage("exact-progress",{status:"in_progress",channel:"commentary",end_turn:false,content:{content_type:"text",parts:["EXACT_PUBLIC_PROGRESS"]}}));
          pair(deliveryMessage("draft",{end_turn:true,content:{content_type:"text",parts:['{"literal":"<badge>exact</badge>"}']}}));
        } else if (mode==="stopped") {
          pair(deliveryMessage("stopped",{status:"finished_partial_completion",end_turn:true,metadata:{finish_details:{type:"interrupted",reason:"client_stopped"}}}));
        } else if (mode==="policy") {
          a.onError({errorCode:"content_policy_violation",message:"Synthetic native refusal"});
          a.onError({errorCode:"backend_http_503",message:"Later transport failure"});
          pair(deliveryMessage("after-policy",{end_turn:true,content:{content_type:"text",parts:["FIXTURE_PRIVATE_AFTER_POLICY"]}}));
        } else if (mode==="conflict") {
          const update={type:"message",conversationId:chat,message:deliveryTerminal};
          a.onDecodedEvent({update,payload:{conversation_id:"foreign-chat"}});a.onUpdate(update);
        }
        const beforeDone=env.streamUpdates.length;
        a.onComplete({reason:mode==="unknown"?"eof":"done"});
        assert.deepEqual(env.streamUpdates.slice(beforeDone).filter(e=>e.kind==="item_upsert"||e.kind==="item_remove"),[],mode);
        return {streamRequestId:"native-fixture-stream"};
      }});
    if(input && mode==="exact")assert.equal(input.params.preserve_text,true);
    const params=input?.params || {lane_id:"native-fixture-"+mode,prompt:"fixture"};
    const result=await env.driver.sendMessage({...params,model:"fixture-model-thinking",push_events:true,preserve_text:exact});
    assert.equal(env.startCalls.length,1,mode);
    assert.deepEqual(reads,["/backend-api/me",...(origin?[`/backend-api/conversation/${chat}`]:[])],mode);
    if(origin)assert.equal(env.startCalls[0].request.parent_message_id,"committed-fixture-head");
    const expected=mode==="stopped"?"stopped":["policy","unknown","conflict"].includes(mode)?"unknown":"settled";
    assert.equal(result.state,expected,mode);
    assert.equal(result.chat_id,chat,mode);
    const events=env.streamUpdates.filter(e=>e.kind==="item_upsert");
    assert.ok(events.every(e=>e.order==="tail"||e.order==="keep"),mode);
    assert.ok(!JSON.stringify({events,result}).includes("FIXTURE_PRIVATE_"));
    assert.ok(!JSON.stringify({events,result}).includes("FIXTURE_MALFORMED_PRIVATE"));
    if (["normal","final","revised"].includes(mode)) {
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind]),[
        ["thought:summary:1","reasoning_summary"],["answer:draft","partial_answer"],
        ["mcp:tool-call","reasoning_summary"],["mcp:tool-result","reasoning_summary"],
        ["commentary:progress-a","commentary"],["commentary:progress-b","commentary"],
        [mode==="revised"?"answer:draft":"answer:final","answer"],...(mode!=="final"?[["commentary:trailing","commentary"]]:[]),
      ]);
      assert.equal(events[2].text,"Running TermuxFixture.no_effect");
      assert.equal(events[3].text,"Failed TermuxFixture.no_effect");
      assert.equal(events[4].text,events[5].text);
      assert.equal(result.assistant_text,'VISIBLE_FIXTURE_ANSWER <badge color="success">Ready</badge> `Vec<T>`');
      if(mode==="revised")assert.deepEqual(Array.from(result.items,i=>[i.id,i.kind]),[
        ["thought:summary:1","reasoning_summary"],["mcp:tool-call","reasoning_summary"],["mcp:tool-result","reasoning_summary"],
        ["commentary:progress-a","commentary"],["commentary:progress-b","commentary"],["answer:draft","answer"],["commentary:trailing","commentary"],
      ]);
    } else if (mode.startsWith("w2-active-")) {
      const revisions={
        "w2-active-append":["Initial","Initial again $6"],
        "w2-active-incompatible":["Check `old`","Revised `new`"],
        "w2-active-same-prefix":["Check `old`","Check `new`"],
        "w2-active-held":["Initial","`new`"],
      };
      const [old,changed]=revisions[mode];
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind,e.text,e.order,e.committed]),[
        ["commentary:a","commentary",old,"tail",false],["commentary:b","commentary","$5","tail",false],["commentary:c","commentary","`held`","tail",false],
        ["commentary:a","commentary",changed,"tail",false],...(!exact?[["answer:f","answer","Final","tail",true]]:[]),
        ["commentary:a","commentary",changed,"keep",true],["commentary:b","commentary","$5","keep",true],["commentary:c","commentary","`held`","keep",true],
      ],mode);
      assert.equal(env.streamUpdates.filter(e=>e.kind==="item_remove").length,0,mode);
      assert.deepEqual(Array.from(result.items,i=>[i.id,i.kind,i.text]),[
        ["commentary:b","commentary","$5"],["commentary:c","commentary","`held`"],["commentary:a","commentary",changed],["answer:f","answer","Final"],
      ],mode);
    } else if (mode.startsWith("w2-overbound-")) {
      const reappear=mode==="w2-overbound-reappear";
      assert.deepEqual(env.streamUpdates.filter(e=>e.kind==="item_upsert"||e.kind==="item_remove").map(e=>[e.kind,e.item_id,e.item_kind??null,e.text??null,e.order??null,e.committed??null]),[
        ...(!exact?[["item_upsert","answer:a","answer","Check `old`","tail",false]]:[]),
        ["item_upsert","commentary:b","commentary","$5","tail",false],
        ...(!exact?[["item_remove","answer:a",null,null,null,null],...(reappear?[["item_upsert","answer:a","answer","New","tail",false]]:[]),["item_upsert","answer:f","answer","Final","tail",true]]:[]),
      ],mode);
      assert.deepEqual(Array.from(result.items,i=>[i.id,i.kind,i.text]),[
        ["commentary:b","commentary","$5"],...(reappear?[["answer:a","partial_answer","New"]]:[]),["answer:f","answer","Final"],
      ],mode);
      assert.equal(result.error,reappear?undefined:"native_content_bound",mode);
      assert.equal(result.message_id,"f",mode);
      assert.equal(result.remote_head,undefined,mode);
    } else if (mode.startsWith("r3-explicit-")) {
      const a=mode==="r3-explicit-visible"?"First":"$5";
      const b=["r3-explicit-visible","r3-explicit-hint","r3-explicit-hint-final"].includes(mode)?"$6":"$5";
      const shape=events.map(e=>[e.item_id,e.item_kind,e.text,e.committed]);
      const A=(text,kind,committed)=>["answer:a",kind,text,committed];
      const B=(text,kind,committed)=>["answer:b",kind,text,committed];
      const C=(committed)=>["commentary:comment","commentary","Checking `fixture`",committed];
      let expected,settled;
      if(mode==="r3-explicit-committed-phase") {
        expected=[A("$5","partial_answer",true),B("$6","answer",false),A("$5","answer",true)];
        settled=[["answer:b","partial_answer","$6"],["answer:a","answer","$5"]];
      } else if(mode==="r3-explicit-hint-final") {
        expected=[A(a,"answer",false),B(b,"answer",false),A(a,"partial_answer",false),A(a,"partial_answer",true),["answer:f","answer","Final",true]];
        settled=[["answer:b","partial_answer",b],["answer:a","partial_answer",a],["answer:f","answer","Final"]];
      } else if(mode==="r3-explicit-hint") {
        expected=[A(a,"answer",false),B(b,"answer",false),A(a,"partial_answer",false),A(a,"partial_answer",true)];
        settled=[["answer:b","answer",b],["answer:a","partial_answer",a]];
      } else if(mode==="r3-explicit-revision") {
        expected=[A(a,"answer",false),B(b,"answer",false),A(a,"partial_answer",true),B("$6","answer",false),C(false),B("$6","answer",true)];
        settled=[["answer:a","partial_answer",a],["commentary:comment","commentary","Checking `fixture`"],["answer:b","answer","$6"]];
      } else {
        expected=[A(a,"answer",false),B(b,"answer",false),A(a,"partial_answer",true),B(b,"answer",true)];
        settled=[["answer:a","partial_answer",a],["answer:b","answer",b]];
      }
      console.log("R3_JS="+JSON.stringify({mode,shape,items:result.items}));
      assert.deepEqual(shape,exact?expected.filter(e=>!["answer","partial_answer"].includes(e[1])):expected,mode);
      const orders=mode==="r3-explicit-committed-phase"?["tail","tail","tail"]:mode==="r3-explicit-hint-final"?["tail","tail","tail","keep","tail"]:mode==="r3-explicit-hint"?["tail","tail","tail","keep"]:mode==="r3-explicit-revision"?["tail","tail","keep","tail","tail","tail"]:["tail","tail","keep","tail"];
      assert.deepEqual(events.map(e=>e.order),exact?orders.filter((_,i)=>!["answer","partial_answer"].includes(expected[i][1])):orders,mode);
      assert.deepEqual(Array.from(result.items,x=>[x.id,x.kind,x.text]),settled,mode);
      assert.equal(result.assistant_text,mode==="r3-explicit-hint-final"?"Final":mode==="r3-explicit-revision"?"$6":mode==="r3-explicit-committed-phase"?"$5":b);
    } else if (mode.startsWith("r2-phase-")) {
      const first=mode==="r2-phase-held"?"$5":"First";
      const actual=events.map(e=>[e.item_id,e.item_kind,e.text,e.committed,e.streamable]);
      assert.deepEqual(actual,[
        ["answer:phase-a","answer",first,false,true],
        ["answer:phase-b","answer","$6",false,true],
      ]);
      assert.deepEqual(Array.from(result.items,x=>[x.id,x.kind,x.text]),[
        ["answer:phase-a","partial_answer",first],["answer:phase-b","answer","$6"],
      ]);
      assert.equal(result.assistant_text,"$6");
      console.log("R2_PHASE_JS="+JSON.stringify({mode,actual,items:result.items}));

    } else if (mode === "r2-order") {
      assert.equal(result.assistant_text,"Draft");
      assert.deepEqual(Array.from(result.items,x=>[x.id,x.text]),[
        ["commentary:c","`held`"],["commentary:b","$6"],["answer:draft","Draft"],
        ["mcp:call","Running MCP tool"],["mcp:result","Completed MCP tool"],["commentary:late","Actual late $8"],
      ]);
    } else if (mode === "r2-withdraw") {
      assert.equal(result.assistant_text,"Final");
      assert.equal(env.streamUpdates.filter(x=>x.kind==="item_remove"&&x.item_id==="commentary:c").length,1);
      assert.equal(env.streamUpdates.filter(x=>x.kind==="item_remove"&&x.item_id==="commentary:d").length,1);

    } else if (mode.startsWith("review-inline-")) {
      const answer=mode==="review-inline-answer", revised=mode==="review-inline-revision";
      const closed=mode.endsWith("committed"), id=answer?"answer:preamble":"commentary:preamble";
      const observations=events.filter(e=>e.item_id===id);
      assert.deepEqual(observations.map(e=>[e.text,e.committed,e.streamable]),[
        [inlineText,closed,true],...(revised?[["Revised: $6",false,true]]:[]),
      ]);
      assert.deepEqual(Array.from(result.items,x=>[x.kind,x.text]),[
        ...(!revised?[[answer?"partial_answer":"commentary",inlineText]]:[]),
        ["reasoning_summary","Running MCP tool"],["reasoning_summary","Completed MCP tool"],
        ...(revised?[["commentary","Revised: $6"]]:[]),["answer","PROBE_FINAL"],
      ]);
    } else if (mode.startsWith("progress-")) {
      const closed=mode==="progress-committed";
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind,e.committed,e.text]),[
        ["commentary:preamble","commentary",closed,"PROBE_PUBLIC_PREAMBLE"],
        ["mcp:call","reasoning_summary",closed,"Running MCP tool"],
        ["mcp:result","reasoning_summary",true,"Completed MCP tool"],
        ["answer:final","answer",true,"PROBE_FINAL"],
      ]);
      assert.deepEqual(Array.from(result.items,x=>x.text),["PROBE_PUBLIC_PREAMBLE","Running MCP tool","Completed MCP tool","PROBE_FINAL"]);
    } else if (mode==="uninterrupted") {
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind,e.committed,e.text]),[
        ["answer:single","partial_answer",false,"SINGLE_SOURCE_BEGIN"],
        ["answer:single","partial_answer",false,"SINGLE_SOURCE_BEGIN END"],
        ["answer:single","answer",true,"SINGLE_SOURCE_BEGIN END"],
      ]);
      assert.equal(result.assistant_text,"SINGLE_SOURCE_BEGIN END");
    } else if (mode==="late-partial" || mode==="interrupted-final") {
      const partial=mode==="late-partial";
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind,e.committed]),[
        ["answer:late-a","answer",false],
        ["commentary:late-t","commentary",true],
        [partial?"answer:late-b":"answer:late-a","answer",true],
      ]);
      assert.equal(result.assistant_text,partial?"Final":"Draft");
      assert.deepEqual(Array.from(result.items,i=>[i.id,i.kind]),partial?[
        ["answer:late-a","partial_answer"],["commentary:late-t","commentary"],["answer:late-b","answer"],
      ]:[["commentary:late-t","commentary"],["answer:late-a","answer"]]);
    } else if (mode==="empty" || mode==="partial") {
      assert.equal(result.output_unavailable,true);assert.equal(result.assistant_text,"");
      assert.equal(result.items.length,mode==="partial"?1:0);
    } else if (mode==="exact") {
      assert.ok(!events.some(e=>e.text==="DRAFT_NOT_EXACT"));
      assert.equal(result.assistant_text,'{"literal":"<badge>exact</badge>"}');
      assert.deepEqual(events.map(e=>[e.item_id,e.item_kind,e.committed,e.streamable,e.text]),[
        ["commentary:exact-progress","commentary",false,true,"EXACT_PUBLIC_PROGRESS"],
      ]);
      assert.deepEqual(Array.from(result.items,i=>[i.id,i.kind,i.text]),[["commentary:exact-progress","commentary","EXACT_PUBLIC_PROGRESS"],["answer:draft","answer",'{"literal":"<badge>exact</badge>"}']]);
    } else if (mode==="policy") {
      assert.equal(result.error,"content_policy_violation");
      assert.equal(events.length,0);
    } else if (mode==="conflict") {
      assert.equal(result.error,"native_chat_changed");assert.equal(events.length,0);
    }
    if(external)console.log("A5_STREAM_RESULT="+Buffer.from(JSON.stringify({result,identity:env.identityUpdates,events:env.streamUpdates,sends:env.startCalls.length,reads})).toString("hex"));
  }
});

test("public progress is ready independently of closure, with source revisions and exclusions", async () => {
  for (const status of ["in_progress",undefined]) {
    const commentary=deliveryMessage("progress-a",{status,channel:"commentary",end_turn:false,content:{content_type:"text",parts:["Observed"]}});
    const other={...commentary,id:"progress-b"};
    const revised={...commentary,content:{content_type:"text",parts:["Revised"]}};
    const hidden={...revised,metadata:{is_visually_hidden_from_conversation:true},content:{content_type:"text",parts:["FIXTURE_PRIVATE_HIDDEN"]}};
    const call=deliveryMessage("call-a",{status,recipient:"native tool envelope",channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_ARG"},metadata:{connector_tool_payload:{}}});
    const named={...call,recipient:"TermuxFixture.no_effect",metadata:{chatgpt_sdk:{}}};
    const withdrawn={...named,metadata:{clientOnlyMessage:{}}};
    const result=deliveryMessage("result",{status,author:{role:"tool",name:"TermuxFixture.no_effect"},channel:"commentary",content:{content_type:"code",text:"FIXTURE_PRIVATE_RESULT"},metadata:{tool_response_metadata:{call_tool_result:{isError:true}}}});
    const thought=deliveryMessage("thought",{status,channel:"analysis",content:{content_type:"thoughts",thoughts:[{summary:"Public thought"}]}});
    const recap=deliveryMessage("recap",{status,channel:"analysis",content:{content_type:"reasoning_recap",content:"Public recap"}});
    const reclassified={...other,channel:"final",end_turn:false};
    const updates=[commentary,{...commentary},other,revised,hidden,call,{...call},named,withdrawn,result,
      {...result,status:"finished_successfully"},thought,recap,reclassified,deliveryTerminal];
    const h=await deliveryProjection(updates);
    const observed=i=>h.perUpdate[i].filter(e=>e.kind==="item_upsert"||e.kind==="item_remove");
    const ready=(id,text)=>["item_upsert",id,text,false,true];
    const shape=i=>observed(i).map(e=>[e.kind,e.item_id,e.text,e.committed,e.streamable]);
    assert.deepEqual(shape(0),[ready("commentary:progress-a","Observed")]);
    assert.deepEqual(shape(1),[]);
    assert.deepEqual(shape(2),[ready("commentary:progress-b","Observed")]);
    assert.deepEqual(shape(3),[ready("commentary:progress-a","Revised")]);
    assert.deepEqual(shape(4),[["item_remove","commentary:progress-a",undefined,undefined,undefined]]);
    assert.deepEqual(shape(5),[ready("mcp:call-a","Running MCP tool")]);
    assert.deepEqual(shape(6),[]);
    assert.deepEqual(shape(7),[ready("mcp:call-a","Running TermuxFixture.no_effect")]);
    assert.deepEqual(shape(8),[["item_remove","mcp:call-a",undefined,undefined,undefined]]);
    assert.deepEqual(shape(9),[]);
    assert.deepEqual(shape(10),[["item_upsert","mcp:result","Failed TermuxFixture.no_effect",true,false]]);
    assert.deepEqual(shape(11),[["item_upsert","thought:thought:1","Public thought",false,false]]);
    assert.deepEqual(shape(12),[["item_upsert","recap:recap","Public recap",false,false]]);
    assert.deepEqual(shape(13),[ready("answer:progress-b","Observed"),["item_remove","commentary:progress-b",undefined,undefined,undefined]]);
    assert.ok(!h.live.items.some(i=>["commentary:progress-a","commentary:progress-b","mcp:call-a"].includes(i.id)));
    assert.ok(!JSON.stringify(h.events).includes("FIXTURE_PRIVATE_"));
    assertLiveOutput(h,"qualified-final",deliveryTerminal.id);
  }
});

test("native connector envelopes project public progress without exposing payloads", async () => {
  const chat = "chat-native-connector";
  const env = createMockEnv({ apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acct" } } },
    completionBehavior(a) {
      const emit = (id, shape) => a.onUpdate({ type: "message", conversationId: chat, message: deliveryMessage(id, shape) });
      const code = { content_type: "code", text: "FIXTURE_PRIVATE_TOOL_PAYLOAD" };
      a.onEarlyStreamHandoff(chat);
      emit("call", { recipient: "native tool envelope", content: code, metadata: { connector_tool_payload: {} } });
      emit("hidden", { recipient: "native tool envelope", content: code,
        metadata: { connector_tool_payload: {}, is_visually_hidden_from_conversation: true } });
      emit("result", { author: { role: "tool" }, channel: "commentary", content: code,
        metadata: { invoked_plugin: {}, invoked_resource: {} } });
      emit("ordinary-tool", { author: { role: "tool" }, content: code, metadata: { invoked_resource: {} } });
      emit("final", { channel: "final", end_turn: true, content: { content_type: "text", parts: ["DONE"] } });
      a.onComplete({ reason: "done" });
      return { streamRequestId: "native-connector-fixture" };
    },
  });
  const out = await env.driver.sendMessage({ lane_id: "native-connector-lane", model: "fixture-model-thinking", prompt: "fixture", push_events: true });
  assert.equal(out.state, "settled");
  assert.equal(out.assistant_text, "DONE");
  const items = env.streamUpdates.filter(e => e.kind === "item_upsert");
  assert.deepEqual(items.map(e => e.text), ["Running MCP tool", "Completed MCP tool", "DONE"]);
  assert.ok(!JSON.stringify({ out, items }).includes("FIXTURE_PRIVATE_TOOL_PAYLOAD"));
});

test("A5 committed origin accepts structurally selected empty history, fences active or wrong branch", async () => {
  const chat="committed-structural",root="committed-root",user="committed-user",head="committed-head";
  for (const mode of ["empty","missing-status","active","foreign-anchor","later-active","later-complete"]) {
    const mapping={
      [root]:{id:root,parent:null,message:null},
      [user]:{id:user,parent:root,message:deliveryMessage(user,{author:{role:"user"},channel:null})},
      [head]:{id:head,parent:user,message:deliveryMessage(head,{status:mode==="active"?"in_progress":mode==="missing-status"?undefined:"finished_successfully",end_turn:undefined,content:{content_type:"text",parts:[""]}})},
    };
    let current_node=head;
    if(mode==="foreign-anchor")mapping[head].parent=root;
    if(mode.startsWith("later-")){
      mapping.laterUser={id:"laterUser",parent:head,message:deliveryMessage("laterUser",{author:{role:"user"},channel:null})};
      mapping.laterAnswer={id:"laterAnswer",parent:"laterUser",message:deliveryMessage("laterAnswer",{status:mode==="later-active"?"in_progress":"finished_successfully",end_turn:true})};
      current_node="laterAnswer";
    }
    const reads=[];
    const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct"}},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:{conversation_id:chat,gizmo_id:null,current_node,mapping}}},
      afterBackendCall:url=>reads.push(url)});
    const result=await env.driver.sendMessage({chat_id:chat,lane_id:"committed-next",model:"fixture-model-thinking",push_events:true,
      native_candidate:{parent_message_id:user,previous_origin:{user_message_id:user,parent_message_id:root,fresh_chat:true},messages:[{id:"next-user",role:"user",parts:["next"]}]}});
    const accept=["empty","missing-status","later-complete"].includes(mode);
    assert.equal(result.state,accept?"settled":"rejected",mode);
    assert.equal(env.startCalls.length,accept?1:0,mode);
    if(accept)assert.equal(env.startCalls[0].request.parent_message_id,current_node);
    else assert.ok(["generation_already_active","native_reconciliation_required"].includes(result.error),mode);
    assert.deepEqual(reads,["/backend-api/me",`/backend-api/conversation/${chat}`],mode);
  }
});

test("A6.2 producer order, immediate readiness, exact suppression and local overbound withdrawal", async () => {
  const a=deliveryMessage("order-a",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["$5"]}});
  const b=deliveryMessage("order-b",{status:"in_progress",end_turn:true,content:{content_type:"text",parts:["$6"]}});
  const hint={...a,end_turn:false};
  const close={...hint,status:"finished_partial_completion"};
  const final=deliveryMessage("order-final",{end_turn:true,content:{content_type:"text",parts:["Final"]}});
  const trace=await deliveryProjection([a,b,hint,close,final]);
  const ops=trace.events.filter(e=>e.kind==="item_upsert");
  assert.deepEqual(ops.map(e=>[e.item_id,e.item_kind,e.order,e.committed]),[
    ["answer:order-a","answer","tail",false],["answer:order-b","answer","tail",false],
    ["answer:order-a","partial_answer","tail",false],["answer:order-a","partial_answer","keep",true],
    ["answer:order-final","answer","tail",true],
  ]);
  assert.deepEqual(Array.from(trace.live.items,i=>[i.id,i.kind,i.text]),[
    ["answer:order-b","partial_answer","$6"],["answer:order-a","partial_answer","$5"],["answer:order-final","answer","Final"],
  ]);
  const commentary=deliveryMessage("order-commentary",{status:undefined,channel:"commentary",end_turn:false,content:{content_type:"text",parts:["Checking "] }});
  const request=deliveryMessage("order-request",{status:"in_progress",recipient:"TermuxFixture.no_effect",metadata:{chatgpt_sdk:{}},content:{content_type:"text",parts:["PRIVATE_PAYLOAD"]}});
  const progress=await deliveryProjection([commentary,request,final]);
  assert.deepEqual(progress.perUpdate.slice(0,2).map(events=>events.filter(e=>e.kind==="item_upsert").map(e=>[e.item_kind,e.streamable,e.committed,e.order,e.text])),[
    [["commentary",true,false,"tail","Checking "]],
    [["reasoning_summary",true,false,"tail","Running TermuxFixture.no_effect"]],
  ]);
  const bound=1024*1024;
  const huge={...a,content:{content_type:"text",parts:["x".repeat(bound+1)]}};
  const hugeAgain={...a,content:{content_type:"text",parts:["x".repeat(bound+2)]}};
  const bounded={...a,content:{content_type:"text",parts:["Bounded"]}};
  for(const preserveText of [false,true]){
    const h=await deliveryProjection([a,huge,hugeAgain,bounded,final],{preserveText});
    const events=h.events.filter(e=>e.kind==="item_upsert"||e.kind==="item_remove");
    assert.deepEqual(events.map(e=>[e.kind,e.item_id,e.order??null]),preserveText?[]:[
      ["item_upsert","answer:order-a","tail"],["item_remove","answer:order-a",null],
      ["item_upsert","answer:order-a","tail"],["item_upsert","answer:order-final","tail"],
    ]);
    assert.deepEqual(Array.from(h.live.items,i=>[i.id,i.kind,i.text]),[
      ["answer:order-a","partial_answer","Bounded"],["answer:order-final","answer","Final"],
    ]);
    const first=await deliveryProjection([huge,hugeAgain,final],{preserveText});
    assert.ok(!first.events.some(e=>e.item_id==="answer:order-a"));
    assert.equal(first.live.error,"native_content_bound");
  }
});

// Exact original-lane evidence after local terminal or transport handoff.
const deliveryProgress=deliveryMessage("o1-progress",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["PROGRESS"]}});
const lateDeliveryFinal=deliveryMessage("o1-final",{end_turn:true,content:{content_type:"text",parts:["FINAL"]}});
const observeDeliveryGraph=async h=>{
  const env=h.makeColdEnv();
  const outcome=await env.driver.observeChat(h.origin);
  assert.equal(env.startCalls.length,0);
  if(outcome.state==="settled"){
    assert.equal(outcome.user_message_id,h.origin.user_message_id);
    assert.equal(outcome.parent_message_id,h.origin.parent_message_id);
    assert.equal(outcome.remote_head,h.graph.current_node);
  } else {
    assert.equal(outcome.user_message_id,undefined);
    assert.equal(outcome.parent_message_id,undefined);
  }
  return {outcome,history:await env.driver.readChat({chat_id:h.origin.chat_id})};
};
const addDeliveryGraphMessage=(h,msg,parent=h.graph.current_node,selected=true)=>{
  h.graph.mapping[msg.id]={id:msg.id,parent,message:msg};
  if(selected)h.graph.current_node=msg.id;
};
test("settled outputless live lane is immutable while a fresh exact graph can prove late output",async()=>{
  const h=await deliveryProjection([deliveryProgress]);
  assertLiveOutput(h,"",null);assert.equal(h.cold.state,"unknown");
  const before=h.counts(), eventCount=h.events.length;
  // A final arrives after the caller has received the first settled snapshot.
  h.callback.onDecodedEvent({update:{type:"message",conversationId:h.origin.chat_id,message:lateDeliveryFinal}});
  h.callback.onUpdate({type:"message",conversationId:h.origin.chat_id,message:lateDeliveryFinal});
  h.callback.onComplete({reason:"done"});
  addDeliveryGraphMessage(h,lateDeliveryFinal);
  assert.deepEqual(JSON.parse(JSON.stringify(await h.env.driver.observeChat(h.origin))),JSON.parse(JSON.stringify(h.live)));
  assert.equal(h.events.length,eventCount);assert.deepEqual(h.counts(),before);
  const after=await observeDeliveryGraph(h);
  assert.equal(after.outcome.state,"settled");assert.equal(after.outcome.message_id,lateDeliveryFinal.id);
  assert.equal(after.outcome.assistant_text,"FINAL");assert.equal(after.history.messages.at(-1).text,"FINAL");
  assert.ok(!after.outcome.output_unavailable);
  console.log("NATIVE_EVIDENCE late-final",JSON.stringify({initial:h.live.state,initialAnswer:h.live.assistant_text,liveReadsDelta:h.counts().reads-before.reads,lateEvents:h.events.length-eventCount,cold:after.outcome.state,coldAnswer:after.outcome.assistant_text,starts:h.counts().starts}));
});
test("hidden and unselected sibling finals cannot prove selected original output",async()=>{
  const hidden={...lateDeliveryFinal,metadata:{is_visually_hidden_from_conversation:true}};
  const h=await deliveryProjection([deliveryProgress,hidden]);
  assertLiveOutput(h,"",null);assert.equal(h.cold.state,"unknown");
  assert.ok(!h.history.messages.some(m=>m.id===hidden.id));
  const sibling={...lateDeliveryFinal,id:"o1-sibling"};
  addDeliveryGraphMessage(h,sibling,h.origin.user_message_id,false);
  const excluded=await observeDeliveryGraph(h);
  assert.equal(excluded.outcome.state,"unknown");assert.ok(!excluded.history.messages.some(m=>m.id===sibling.id));
  h.graph.current_node=sibling.id;
  const selected=await observeDeliveryGraph(h);
  assert.equal(selected.outcome.state,"settled");assert.equal(selected.outcome.assistant_text,"FINAL");
  console.log("NATIVE_EVIDENCE graph exclusion",JSON.stringify({hidden:true,siblingInitiallySelected:false,initial:"unknown",selected:selected.outcome.state}));
});
test("later foreign user and stale sibling graph cannot settle the original lane",async()=>{
  const h=await deliveryProjection([deliveryProgress]);
  const later=deliveryMessage("o1-later-user",{author:{role:"user"},channel:undefined,end_turn:undefined,content:{content_type:"text",parts:["LATER USER"]}});
  addDeliveryGraphMessage(h,later);addDeliveryGraphMessage(h,lateDeliveryFinal);
  const after=await observeDeliveryGraph(h);
  assert.equal(after.outcome.state,"unknown");assert.equal(after.outcome.assistant_text,undefined);
  assert.equal(after.history.messages.at(-1).text,"FINAL");
  // Selected stale sibling excludes the admitted user; history is not proof.
  const siblingUser={...later,id:"o1-sibling-user"};
  addDeliveryGraphMessage(h,siblingUser,h.origin.parent_message_id);addDeliveryGraphMessage(h,{...lateDeliveryFinal,id:"o1-sibling-final"});
  assert.equal((await observeDeliveryGraph(h)).outcome.state,"unknown");
  console.log("NATIVE_EVIDENCE foreign and stale head",JSON.stringify({laterUser:"unknown",sibling:"unknown",starts:h.counts().starts}));
});
test("terminal output evidence distinguishes genuine empty, partial, absent final and EOF",async()=>{
  const empty=await deliveryProjection([deliveryEmpty]);
  assertDeliveryOutput(empty,"",deliveryEmpty.id);
  const partial=deliveryMessage("o1-partial",{end_turn:false,content:{content_type:"text",parts:["PARTIAL"]}});
  const p=await deliveryProjection([partial]);
  assertLiveOutput(p,"",null);assert.ok(p.live.items.some(i=>i.kind==="partial_answer"&&i.text==="PARTIAL"));
  assert.equal(p.cold.state,"unknown");
  const missing=await deliveryProjection([deliveryProgress]);
  assertLiveOutput(missing,"",null);assert.equal((await observeDeliveryGraph(missing)).outcome.state,"unknown");
  const eof=await deliveryProjection([deliveryProgress],{reason:"eof"});
  assert.equal(eof.live.state,"unknown");assert.equal(eof.cold.state,"unknown");
  console.log("NATIVE_EVIDENCE absence matrix",JSON.stringify({empty:[empty.live.state,empty.cold.state],partial:[p.live.state,p.cold.state],missing:[missing.live.state,missing.cold.state],eof:[eof.live.state,eof.cold.state]}));
});
test("tool result and transport handoff do not settle execution before original terminal",async()=>{
  let cb;
  const chat="o1-result-handoff";
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"o1-account"}}},completionBehavior(args){
    cb=args;args.onEarlyStreamHandoff(chat);
    // A synthetic public connector result (not proof of upstream model consumption).
    args.onUpdate({type:"message",conversationId:chat,message:{id:"tool-result",author:{role:"tool",name:"TermuxFixture.example"},status:"finished_successfully",end_turn:false,content:{content_type:"code",parts:["FIXTURE"]},metadata:{tool_response_metadata:{mcp_tool_result:{}}}}});
    args.onTransportClose();args.onPrematureTermination();
    args.onError({message:"synthetic transport lost"});
    return {streamRequestId:"o1-stream"};
  }});
  const first=await env.driver.sendMessage({lane_id:"o1-handoff-lane",prompt:"synthetic",push_events:true});
  assert.equal(first.state,"unknown");
  assert.ok(env.streamUpdates.some(e=>e.kind==="item_upsert"&&e.text==="Completed TermuxFixture.example"));
  cb.onUpdate({type:"message",conversationId:chat,message:lateDeliveryFinal});cb.onComplete({reason:"done"});
  const last=await env.driver.observeChat({lane_id:"o1-handoff-lane",chat_id:chat,local_only:true});
  assert.equal(last.state,"settled");assert.equal(last.assistant_text,"FINAL");assert.equal(env.startCalls.length,1);
  console.log("NATIVE_EVIDENCE result handoff",JSON.stringify({toolResultObserved:true,transportLost:first.state,recovered:last.state,starts:env.startCalls.length}));
});

// O2RV1: exercise the real page driver via its maintained mock Native/graph owner harness.
// Explicit end_turn:false is partial, even when the retained graph status is in_progress.
// A later qualified terminal proves execution, not that preceding partial is final text.
const o2rPart=(text,status="in_progress")=>deliveryMessage("o2r-partial",{
  status,end_turn:false,content:{content_type:"text",parts:[text]}});
const o2rFinal=text=>deliveryMessage("o2r-final",{
  end_turn:true,content:{content_type:"text",parts:[text]}});
const o2rCheck=async(label,records,want)=>{
  const h=await deliveryProjection(records);
  const view=r=>({state:r.state,id:r.message_id,bytes:Buffer.byteLength(r.assistant_text??""),
    unavailable:!!r.output_unavailable,exact:r.assistant_text===want});
  const expected={state:"settled",id:"o2r-final",bytes:Buffer.byteLength(want),unavailable:!want,exact:true};
  console.log("O2RV1",label,JSON.stringify({live:view(h.live),cold:view(h.cold)}));
  assert.deepEqual(view(h.live),expected,label+" live");
  assert.deepEqual(view(h.cold),expected,label+" cold");
};
test("O2RV1 controls partial vs final",async()=>{
  await o2rCheck("final-only",[o2rFinal("FINAL")],"FINAL");
  await o2rCheck("committed-partial",[o2rPart("DRAFT","finished_successfully"),o2rFinal("FINAL")],"FINAL");
  await o2rCheck("explicit-partial-closure",[o2rPart("DRAFT","finished_partial_completion"),o2rFinal("")],"");
});
test("O2RV1 explicit unfinished partial must not contaminate recovered final",async()=>{
  await o2rCheck("short-partial",[o2rPart("DRAFT"),o2rFinal("FINAL")],"FINAL");
});
test("O2RV1 explicit unfinished partial cannot create final from empty terminal",async()=>{
  await o2rCheck("empty-terminal",[o2rPart("DRAFT"),o2rFinal("")],"");
});
test("O2RV1 explicit unfinished partial cannot exhaust recovered final bound",async()=>{
  await o2rCheck("bounded-final",[o2rPart("p".repeat(1024*1024)),o2rFinal("FINAL")],"FINAL");
});

test("O2RV1 follow-up exact tracked recovery excludes explicit partial",async()=>{
  const h=await deliveryProjection([o2rPart("p".repeat(1024*1024)),o2rFinal("FINAL")],{reason:"eof"});
  assert.equal(h.live.state,"unknown");
  const before=h.counts();
  const recovered=await h.env.driver.observeChat(h.origin);
  const after=h.counts();
  assert.equal(after.starts,before.starts);
  assert.equal(after.stops,before.stops);
  assert.equal(after.statusReads,before.statusReads+1);
  assert.equal(after.graphReads,before.graphReads+1);
  assert.equal(recovered.state,"settled");
  assert.equal(recovered.message_id,"o2r-final");
  const local=await h.env.driver.observeChat({...h.origin,local_only:true});
  assert.deepEqual(local,recovered);
  console.log("O2RV1 tracked",JSON.stringify({before:h.live.state,after:recovered.state,bytes:Buffer.byteLength(recovered.assistant_text??""),unavailable:!!recovered.output_unavailable,starts:after.starts,stops:after.stops}));
  assert.deepEqual({exact:recovered.assistant_text==="FINAL",unavailable:!!recovered.output_unavailable},{exact:true,unavailable:false});
});
test("O2RV1 follow-up genuinely oversized final remains unavailable",async()=>{
  await o2rCheck("true-overbound-final",[o2rFinal("f".repeat(1024*1024+1))],"");
});
test("O2RV1 follow-up independent completed final sources remain intact",async()=>{
  const first=deliveryMessage("o2r-first-final",{end_turn:undefined,content:{content_type:"text",parts:["FIRST"]}});
  await o2rCheck("multiple-qualified-final-sources",[first,o2rFinal("FINAL")],"FIRST\n\nFINAL");
});

// O2RV2: different earlier unfinished source and later positively qualified terminal.
// Native done demotes earlier unfinished answer candidates, while cold recovery
// must not infer final phase for an earlier source merely from later terminal proof.
const o2v2Earlier=(status,end_turn,text="UNQUALIFIED")=>deliveryMessage("o2v2-earlier",{
  status,end_turn,content:{content_type:"text",parts:[text]}});
const o2v2Terminal=text=>deliveryMessage("o2v2-terminal",{
  status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:[text]}});
async function o2v2Compare(label,earlier,want) {
  const h=await deliveryProjection([earlier,o2v2Terminal("FINAL")]);
  const v=r=>({state:r.state,id:r.message_id,exact:r.assistant_text===want,
    bytes:Buffer.byteLength(r.assistant_text??""),unavailable:!!r.output_unavailable});
  const expected={state:"settled",id:"o2v2-terminal",exact:true,bytes:Buffer.byteLength(want),unavailable:!want};
  console.log("O2RV2_PHASE",label,JSON.stringify({live:v(h.live),cold:v(h.cold)}));
  assert.deepEqual(v(h.live),expected,label+" live");
  assert.deepEqual(v(h.cold),expected,label+" cold");
}
test("O2RV2_PHASE earlier in_progress explicit final hint is not qualified",async()=>{
  await o2v2Compare("explicit-hint",o2v2Earlier("in_progress",true),"FINAL");
});
test("O2RV2_PHASE earlier in_progress absent end_turn is not qualified",async()=>{
  await o2v2Compare("absent-hint",o2v2Earlier("in_progress",undefined),"FINAL");
});
test("O2RV2_PHASE earlier unknown status is not qualified",async()=>{
  await o2v2Compare("unknown-status",o2v2Earlier("future_status",undefined),"FINAL");
});
test("O2RV2_PHASE earlier unfinished candidate cannot exhaust final bound",async()=>{
  await o2v2Compare("overbound-join",o2v2Earlier("in_progress",true,"x".repeat(1024*1024)),"FINAL");
});
test("O2RV2_PHASE completed prior final sources remain independent",async()=>{
  await o2v2Compare("qualified-multipart",o2v2Earlier("finished_successfully",undefined,"FIRST"),"FIRST\n\nFINAL");
});
test("O2RV2_PHASE committed partial remains excluded",async()=>{
  await o2v2Compare("committed-partial",o2v2Earlier("finished_successfully",false),"FINAL");
});
test("O2RV2_PHASE completed latest revision supersedes draft",async()=>{
  const draft=o2v2Earlier("in_progress",true,"DRAFT");
  const finished={...draft,status:"finished_successfully",end_turn:undefined,content:{content_type:"text",parts:["FIRST"]}};
  const h=await deliveryProjection([draft,finished,o2v2Terminal("FINAL")]);
  assert.equal(h.live.assistant_text,"FIRST\n\nFINAL");
  assert.equal(h.cold.assistant_text,"FIRST\n\nFINAL");
});

// Distinguish scoped Native done-only qualification from a later explicit
// empty/nontext terminal that cannot qualify a different unfinished source.
test("O2RV2_EMPTY earlier draft and explicit empty terminal",async()=>{
  const earlier=o2v2Earlier("in_progress",true,"DRAFT");
  const terminal=o2v2Terminal("");
  const h=await deliveryProjection([earlier,terminal]);
  console.log("O2RV2_EMPTY explicit",JSON.stringify({live:h.live.assistant_text,cold:h.cold.assistant_text,liveId:h.live.message_id,coldId:h.cold.message_id}));
  assert.deepEqual([h.live.state,h.live.message_id,h.live.assistant_text,!!h.live.output_unavailable],["settled",terminal.id,"",true]);
  assertColdOutput(h,"",terminal.id);
});
test("O2RV2_EMPTY done-only candidate remains supported",async()=>{
  const earlier=o2v2Earlier("in_progress",true,"DRAFT");
  const h=await deliveryProjection([earlier]);
  assertLiveOutput(h,"DRAFT",earlier.id);
  assert.equal(h.cold.state,"unknown");
});
test("O2RV2_EMPTY explicit empty with prior committed multipart",async()=>{
  const earlier=o2v2Earlier("finished_successfully",undefined,"FIRST");
  const terminal=o2v2Terminal("");
  const h=await deliveryProjection([earlier,terminal]);
  assertDeliveryOutput(h,"FIRST",terminal.id);
});

// New discriminators only; V1/V2 established other partial, multipart and done-only cases.
const o2v3Draft=(text="DRAFT",id="o2v3-draft")=>deliveryMessage(id,{status:"in_progress",end_turn:true,content:{content_type:"text",parts:[text]}});
const o2v3Final=(text="FINAL",id="o2v3-final")=>deliveryMessage(id,{end_turn:true,content:{content_type:"text",parts:[text]}});
const o2v3View=r=>({state:r.state,id:r.message_id,bytes:Buffer.byteLength(r.assistant_text??""),unavailable:!!r.output_unavailable});
test("O2RV3_PHASE nontext explicit terminal cannot qualify other draft",async()=>{
  for(const content of [{content_type:"code",parts:["NONANSWER"]},{content_type:"multimodal_text",parts:[{content_type:"image_asset_pointer"}]}]){
    const terminal={...o2v3Final(),content};
    const h=await deliveryProjection([o2v3Draft(),terminal],{preserveText:true});
    console.log("O2RV3_PHASE nontext",content.content_type,JSON.stringify({live:o2v3View(h.live),cold:o2v3View(h.cold)}));
    const want={state:"settled",id:terminal.id,bytes:0,unavailable:true};
    assert.deepEqual([o2v3View(h.live),o2v3View(h.cold)],[want,want]);
  }
});
test("O2RV3_PHASE interrupted prior source not qualified by graph terminal",async()=>{
  const interrupted={...o2v3Final("INTERRUPTED","o2v3-interrupted"),end_turn:undefined,metadata:{finish_details:{type:"interrupted",reason:"unknown"}}};
  const h=await deliveryProjection([interrupted,o2v3Final()]);
  console.log("O2RV3_PHASE interrupted",JSON.stringify({live:o2v3View(h.live),cold:o2v3View(h.cold)}));
  // Native has an ambiguous stop and must not invent a terminal. Cold has
  // separately qualified later graph terminal; never include interrupted text.
  assert.equal(h.live.state,"unknown");
  assertColdOutput(h,"FINAL","o2v3-final");
});
test("O2RV3_PHASE hidden/error source controls",async()=>{
  for(const metadata of [{is_visually_hidden_from_conversation:true},{is_error:true}]){
    const bad={...o2v3Final("EXCLUDED","o2v3-excluded"),end_turn:undefined,metadata};
    const h=await deliveryProjection([bad,o2v3Final()]);
    assertDeliveryOutput(h,"FINAL","o2v3-final");
  }
});
test("O2RV3_PHASE same ID revision to nontext/empty and committed multipart",async()=>{
  for(const content of [{content_type:"text",parts:[""]},{content_type:"code",parts:["NONANSWER"]}]){
    const d=o2v3Draft("STALE","o2v3-final");
    const terminal={...o2v3Final(),content};
    const h=await deliveryProjection([deliveryMessage("prior",{content:{content_type:"text",parts:["FIRST"]}}),d,terminal]);
    assertDeliveryOutput(h,"FIRST",terminal.id);
  }
});
test("O2RV3_PHASE exact UTF8 limit excludes provisional source",async()=>{
  const exact="한".repeat(349525)+"x"; // 1048576 UTF-8 bytes
  assert.equal(Buffer.byteLength(exact),1048576);
  const h=await deliveryProjection([o2v3Draft("PRE"),o2v3Final(exact)],{preserveText:true});
  console.log("O2RV3_PHASE utf8",JSON.stringify({live:o2v3View(h.live),cold:o2v3View(h.cold)}));
  assertDeliveryOutput(h,exact,"o2v3-final");
});
test("O2RV3_PHASE true UTF8 oversized terminal remains unavailable",async()=>{
  const h=await deliveryProjection([o2v3Final("한".repeat(349526))],{preserveText:true});
  assertDeliveryOutput(h,"","o2v3-final");
});

// A newly observed account-local 429 while Native prepares a first dispatch.
// Existing Native mock counts actual effects after the awaited admission gate,
// not merely invocation of startCompletionStream.
test("O2RV2_L2 cooldown before first dispatch gate",async()=>{
  let env, failures=0;
  const chat="o2v2-cooldown-read";
  env=createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"fixture"}},
      [`GET /backend-api/conversation/${chat}`]:{status:429,headers:{"Retry-After":"60"},body:{error:"rate_limited"}}},
    async startupBehavior(){
      const blocked=await env.driver.readChat({chat_id:chat});
      assert.equal(blocked.error,"backend_http_429");
      failures++;
    }});
  const r=await env.driver.sendMessage({lane_id:"o2v2-gate",prompt:"fixture",wait_ms:1000});
  assert.equal(failures,1);
  console.log("O2RV2_L2 pre-gate",JSON.stringify({state:r.state,error:r.error,starts:env.startCalls.length,admissions:env.identityUpdates.filter(x=>x.kind==="admission").length}));
  assert.deepEqual({state:r.state,error:r.error,starts:env.startCalls.length},{state:"rejected",error:"backend_http_429",starts:0});
});
test("O2RV2_L2 positive no cooldown startup",async()=>{
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"fixture"}}}});
  const r=await env.driver.sendMessage({lane_id:"o2v2-gate-control",prompt:"fixture",wait_ms:1000});
  assert.equal(r.state,"settled");assert.equal(env.startCalls.length,1);
});
test("O2RV2_L2 negative previously observed cooldown",async()=>{
  const chat="o2v2-cooldown-read";
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"fixture"}},
    [`GET /backend-api/conversation/${chat}`]:{status:429,headers:{"Retry-After":"60"},body:{error:"rate_limited"}}}});
  const blocked=await env.driver.readChat({chat_id:chat});
  assert.equal(blocked.error,"backend_http_429");
  const r=await env.driver.sendMessage({lane_id:"o2v2-gate-control",prompt:"fixture",wait_ms:1000});
  assert.equal(r.state,"rejected");assert.equal(r.error,"backend_http_429");assert.equal(env.startCalls.length,0);
});

// O2RV3: actual Page Driver at the existing one-shot admission event/ACK.
// The fake Native client only counts first effects after beforeFirstDispatch.
function o2v3CooldownEnv(extra={}) {
  return createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"fixture"}},
      "GET /backend-api/conversation/o2v3-rate":{status:429,headers:{"Retry-After":"60"},body:{error:"rate_limited"}}},
    ...extra});
}
test("O2RV3_ACK cooldown while exact admission ACK waits",async()=>{
  let enter;const gate=new Promise(r=>enter=r);
  const env=o2v3CooldownEnv({admissionBehavior(event,ack){enter({event,ack});}});
  const pending=env.driver.sendMessage({lane_id:"o2v3-gate",prompt:"fixture",wait_ms:1000});
  const {event,ack}=await gate;
  assert.equal(env.startCalls.length,0);
  assert.equal(env.driver.acknowledgeAdmission("other-lane",event.token),false);
  assert.equal(env.driver.acknowledgeAdmission(event.lane_id,"wrong-token"),false);
  const rate=await env.driver.readChat({chat_id:"o2v3-rate"});
  assert.equal(rate.error,"backend_http_429");assert.equal(rate.retry_after,"60");
  const acked=ack(),again=ack(),result=await pending;
  const observed=await env.driver.observeChat({lane_id:event.lane_id,local_only:true});
  const actual={acked,again,state:result.state,error:result.error,executed:result.executed,starts:env.startCalls.length,admissions:env.identityUpdates.filter(x=>x.kind==="admission").length,
    exactLane:result.lane_id===event.lane_id,exactUser:result.user_message_id===event.identity.user_message_id,exactParent:result.parent_message_id===event.identity.parent_message_id,
    exactAccount:result.account_id===event.identity.account_id,observed:observed.state};
  console.log("O2RV3_ACK waiting",JSON.stringify(actual));
  assert.deepEqual(actual,{acked:false,again:false,state:"rejected",error:"backend_http_429",executed:false,starts:0,admissions:1,exactLane:true,exactUser:true,exactParent:true,exactAccount:true,observed:"rejected"});
  assert.equal(result.retry_after,"60");
});
test("O2RV3_ACK exact no-cooldown ACK admits once",async()=>{
  let enter;const gate=new Promise(r=>enter=r);
  const env=o2v3CooldownEnv({admissionBehavior(event,ack){enter({event,ack});}});
  const pending=env.driver.sendMessage({lane_id:"o2v3-ok",prompt:"fixture",wait_ms:1000});
  const {event,ack}=await gate;
  assert.equal(env.startCalls.length,0);assert.equal(ack(),true);assert.equal(ack(),false);
  const r=await pending;assert.equal(r.state,"settled");assert.equal(env.startCalls.length,1);
  assert.equal(r.user_message_id,event.identity.user_message_id);
  assert.equal((await env.driver.sendMessage({lane_id:event.lane_id,prompt:"fixture"})).error,"original_lane_exists");
  assert.equal(env.startCalls.length,1);
});
test("O2RV3_ACK after actual first start cooldown does not undo original",async()=>{
  let cb,started,env;
  const gate=new Promise(r=>started=r);
  env=o2v3CooldownEnv({completionBehavior(args){cb=args;started();return {streamRequestId:"owned-stream"};}});
  const pending=env.driver.sendMessage({lane_id:"o2v3-started",prompt:"fixture",wait_ms:1000});
  await gate;assert.equal(env.startCalls.length,1);
  assert.equal((await env.driver.readChat({chat_id:"o2v3-rate"})).error,"backend_http_429");
  cb.onUpdate({type:"message",conversationId:"o2v3-owned",message:deliveryMessage("o2v3-final",{end_turn:true,content:{content_type:"text",parts:["FINAL"]}})});
  cb.onComplete({reason:"done"});
  const r=await pending;assert.equal(r.state,"settled");assert.equal(r.assistant_text,"FINAL");
  const same=await env.driver.observeChat({lane_id:"o2v3-started",local_only:true});assert.equal(same.assistant_text,"FINAL");
  const next=await env.driver.sendMessage({lane_id:"o2v3-next",prompt:"fixture"});
  assert.equal(next.error,"backend_http_429");assert.equal(next.executed,false);
  assert.equal(env.startCalls.length,1);assert.equal(env.stopCalls.length,0);
});
async function run(cancel, model) {
  let release, entered;
  const waiting = new Promise(r=>{release=r});
  const started = new Promise(r=>{entered=r});
  const paths=[];
  const env=createMockEnv({electron:true,preserveOmission:true,now:()=>100000,
    nativeIdentity:()=>({id:"account-a",userId:"display-a"}),nativeGuard:()=>"account-a",
    afterBackendCall:(url)=>{paths.push(url);if(url.includes("/conversation/"))entered()},
    apiMap:{"GET /backend-api/conversation/stage2-chat":{status:200,body:b3Graph(),wait:waiting},
      ["GET "+b3ModelsProject]:{status:200,body:stage2Catalog}}});
  const send=env.driver.sendMessage({chat_id:"stage2-chat",lane_id:"cancel-preflight",expected_account_id:"account-a",model,prompt:"fixture",wait_ms:1000});
  await started;
  let stop=null;
  if(cancel) stop=await env.driver.stopGeneration({lane_id:"cancel-preflight"});
  const atStop=paths.slice(); release();
  const result=await send;
  const actual={state:result.state,executed:result.executed,stop:stop?.state??null,stopExecuted:stop?.executed??null,atStop,paths,starts:env.startCalls.length};
  console.log(JSON.stringify(actual));return actual;
}
test("cancelled original may not initiate a new picker REST read after proved preeffect stop",async()=>{
 const r=await run(true,"z-older");assert.equal(r.stop,"rejected");assert.equal(r.stopExecuted,false);assert.equal(r.state,"rejected");assert.equal(r.starts,0);assert.deepEqual(r.paths,r.atStop);
});
test("uncancelled different family picker control",async()=>{
 const r=await run(false,"z-older");assert.equal(r.state,"settled");assert.equal(r.starts,1);assert.deepEqual(r.paths,["/backend-api/conversation/stage2-chat",b3ModelsProject]);
});
test("cancelled exact native model control",async()=>{
 const r=await run(true,"fixture-thinking");assert.equal(r.stop,"rejected");assert.equal(r.state,"rejected");assert.equal(r.starts,0);assert.deepEqual(r.paths,r.atStop);
});

// Two consumers share the same in-flight graph read. Stopping the send must
// not cancel a genuine independent reader or start a picker for the stopped lane.
test("R2 shared graph reader survives stopped lane", {timeout:5000}, async t=>{
  // Keep the real nominal deadline; only this fixture's clock advances on
  // explicit ticks. Scheduler latency cannot manufacture a fetch timeout.
  t.mock.timers.enable({apis:["setTimeout"]});
  for (const expire of [false,true]) {
    let release,entered,mono=100000,readDone=false;
    const waiting=new Promise(r=>release=r),started=new Promise(r=>entered=r);
    const paths=[];
    const advance=ms=>{mono+=ms;t.mock.timers.tick(ms);};
    const env=createMockEnv({electron:true,preserveOmission:true,now:()=>100000,monotonic:()=>mono,
      timers:{setTimeout,clearTimeout},
      nativeIdentity:()=>({id:"account-a",userId:"display-a"}),nativeGuard:()=>"account-a",
      afterBackendCall:url=>{paths.push(url);if(url.includes("/conversation/"))entered();},
      apiMap:{"GET /backend-api/conversation/stage2-chat":{status:200,body:b3Graph(),wait:waiting},
        ["GET "+b3ModelsProject]:{status:200,body:stage2Catalog}}});
    const send=env.driver.sendMessage({chat_id:"stage2-chat",lane_id:"cancel-shared",expected_account_id:"account-a",model:"z-older",prompt:"fixture",wait_ms:1000});
    await started;
    const other=env.driver.readChat({chat_id:"stage2-chat",expected_account_id:"account-a"}).then(r=>{readDone=true;return r;});
    // Drain the synchronous fixture identity/read-join microtasks before
    // stopping either consumer or moving the logical deadline.
    await new Promise(r=>setImmediate(r));
    advance(14999);
    await new Promise(r=>setImmediate(r));
    assert.equal(readDone,false);
    if (expire) {
      advance(1);
      const result=await other;
      assert.equal(result.state,"error");
      assert.equal(result.error,"app_host_fetch_failed");
      assert.equal(result.detail,"app_host_fetch_timeout");
      // Once the deadline has fired, the original may already reject.
    } else {
      assert.equal((await env.driver.stopGeneration({lane_id:"cancel-shared"})).state,"rejected");
    }
    release();
    assert.equal((await send).state,"rejected");
    if (!expire) assert.equal((await other).state,"ok");
    assert.deepEqual(paths,["/backend-api/conversation/stage2-chat"]);
    assert.equal(env.startCalls.length,0);
  }
});

test("R3 utility quoted history preserves native roles, parts, anchor and one start", async () => {
  const env=createB3Env({apiMap:{["GET "+b3ModelsPersonal]:{status:200,body:stage2Catalog}}});
  const history=JSON.stringify({kind:"utility_history",original_role:"assistant",ordinal:2,parts:["  A 끝 \n ", "second"]});
  const plan=[{id:"note",role:"developer",parts:["quoted context only"]},{id:"d",role:"developer",parts:["D"]},{id:"u1",role:"user",parts:["U1"]},{id:"history",role:"user",hidden:true,parts:[history]},{id:"u2",role:"user",parts:[" U2 ","끝"]}];
  const result=await env.driver.sendMessage({model:"fixture",utility:true,temporary:true,lane_id:"utility-history",native_candidate:{parent_message_id:"parent",messages:plan},wait_ms:1000});
  assert.equal(result.state,"settled");
  assert.equal(env.startCalls.length,1);
  assertB3Requests(env,["GET "+b3ModelsPersonal]);
  const request=env.startCalls[0].request;
  assert.equal(request.model,"fixture-instant");
  assert.equal(request.thinking_effort,undefined);
  assert.equal(request.is_do_not_remember,true);
  assert.equal(request.history_and_training_disabled,true);
  assert.deepEqual(Array.from(request.messages,m=>m.author.role),["developer","developer","user","user","user"]);
  assert.deepEqual(Array.from(request.messages,m=>Array.from(m.content.parts)),plan.map(m=>m.parts));
  assert.equal(request.messages[3].metadata.is_visually_hidden_from_conversation,true);
  assert.equal(result.user_message_id,"u2");
});

test("Provider transport counts distinguish observed 429, native failure and local Retry-After without replay", async () => {
  let now = 100000;
  const reads = [], chatPath = "/backend-api/conversation/counter-fixture";
  const env = createMockEnv({electron:true, now:()=>now,
    nativeIdentity:()=>({id:"acc",userId:"display"}), nativeGuard:()=>"acc",
    afterBackendCall:url=>reads.push(url), apiMap:{
      ["GET "+chatPath]:{status:429,headers:{"Retry-After":"3"},body:{error:"fixture"}},
    }, completionBehavior(args) {
      args.onError({responseStatus:429,message:"fixture",responseHeaders:{"Retry-After":"7"}});
      return {streamRequestId:"fixture-stream"};
    }});
  const counts = async () => {
    const {transport_counts:c} = await env.driver.status({account_only:true});
    assert.ok(c, "transport counts are required at the existing status boundary");
    return [c.rest_fetch_calls,c.rest_status_429,c.native_start_calls,c.native_status_429_events];
  };
  assert.deepEqual(await counts(), [0,0,0,0]);
  const read = () => env.driver.readChat({chat_id:"counter-fixture",expected_account_id:"acc"});
  assert.equal((await read()).error,"backend_http_429");
  assert.deepEqual(await counts(), [1,1,0,0]); // one observed transport status
  now += 2999;
  assert.equal((await read()).retry_after,"1");
  assert.deepEqual(await counts(), [1,1,0,0]); // same public 429; no request at all
  assert.deepEqual(reads,[chatPath]);
  now += 1;
  const send = lane_id=>env.driver.sendMessage({lane_id,expected_account_id:"acc",model:"fixture-thinking",prompt:"fixture",push_events:true});
  const native = await send("native");
  assert.equal(native.retry_after,"7");
  assert.deepEqual(await counts(), [1,1,1,1]);
  const held = await send("held");
  assert.equal(held.state,"rejected");
  assert.deepEqual(await counts(), [1,1,1,1]);
  assert.equal(env.startCalls.length,1);
});

test("binding preflight projects only the selected head and checks explicit identities", async () => {
  const read = async graph => {
    const calls = [];
    const env = createMockEnv({electron:true,nativeIdentity:()=>({id:"acc",userId:"display"}),
      nativeGuard:()=>"acc", afterBackendCall:url=>calls.push(url),
      apiMap:{"GET /backend-api/conversation/chat":{status:200,body:graph}}});
    const ret = await env.driver.readChat({chat_id:"chat",verify_account:true,binding_only:true});
    assert.deepEqual(calls,["/backend-api/conversation/chat"]);
    return ret;
  };
  const g = {conversation_id:"chat",gizmo_id:"p",current_node:"head",mapping:{
    head:{id:"head",parent:null,message:deliveryMessage("head")}}};
  assert.deepEqual({...await read(g)}, {state:"ok",chat_id:"chat",account_id:"acc",gizmo_id:"p",current_node:"head"});
  for (const bad of [{...g,conversation_id:"other"},{...g,current_node:"missing"},
    {...g,mapping:{head:{...g.mapping.head,id:"other"}}}]) {
    const row=await read(bad);
    assert.equal(row.state,"error");
    assert.equal(row.current_node,undefined);
  }
});

test("Provider phase measurement on fixed synthetic cold/warm × fresh/resume does not substitute a later turn", async () => {
  const hash = x=>createHash("sha256").update(x).digest("hex");
  const prompt="fixture input", answer="fixture final", prior="fixture history";
  const rows=[];
  for(const warm of [false,true]) for(const resume of [false,true]) {
    const chat="phase-chat", lane="phase-target";
    const phases={}, ingress=[];
    const mark=key=>{ assert.ok(!(key in phases)); phases[key]=performance.now(); };
    const graph={conversation_id:chat,gizmo_id:null,current_node:"prior",mapping:{
      prior:{id:"prior",parent:null,message:deliveryMessage("prior",{end_turn:true,content:{content_type:"text",parts:[prior]}})}}};
    let collecting=false;
    const env=createMockEnv({electron:true,nativeIdentity:()=>({id:"acc",userId:"display"}),nativeGuard:()=>"acc",
      apiMap:{["GET /backend-api/conversation/"+chat]:{status:200,body:graph}},
      admissionBehavior(event,ack){ assert.equal(ack(),true); if(collecting){ assert.equal(event.lane_id,lane); mark("admit"); } },
      afterPublicEvent(event) {
        if(!collecting || event.kind!=="item_upsert") return;
        assert.equal(event.lane_id,lane);
        if(event.item_kind==="commentary" && event.text==="fixture progress") mark("progress");
        if(event.item_kind==="answer" && event.text===answer) { mark("answer"); ingress.push(hash(event.text)); }
      },
      completionBehavior(args) {
        const current=collecting?chat:"warmup-chat";
        args.onEarlyStreamHandoff(current);
        const message=(m)=>{const update={type:"message",conversationId:current,message:m};args.onDecodedEvent({update});args.onUpdate(update);};
        message(deliveryMessage("progress",{channel:"commentary",end_turn:false,content:{content_type:"text",parts:["fixture progress"]}}));
        message(deliveryMessage("final",{end_turn:true,content:{content_type:"text",parts:[answer]}}));
        args.onComplete({reason:"done"});
        return {streamRequestId:(collecting?"target":"warmup")+"-stream"};
      }});
    const send=(id,extend)=>env.driver.sendMessage({lane_id:id,...(extend?{chat_id:chat}:{}),
      expected_account_id:"acc",model:"fixture-thinking",prompt,push_events:true});
    if(warm) assert.equal((await send("priming",false)).state,"settled");
    const counts=async()=>(await env.driver.status({account_only:true})).transport_counts;
    const before=await counts();
    collecting=true;
    const result=await send(lane,resume);
    mark("complete");
    assert.equal(result.state,"settled"); assert.equal(result.lane_id,lane);
    assert.equal(result.chat_id,chat); assert.equal(result.message_id,"final");
    assert.equal(hash(result.assistant_text),hash(answer));
    assert.equal(result.parent_message_id==="prior",resume);
    assert.deepEqual(ingress,[hash(answer)]);
    const after=await counts();
    assert.equal(after.native_start_calls-before.native_start_calls,1);
    assert.ok(phases.admit<=phases.progress && phases.progress<=phases.answer && phases.answer<=phases.complete);
    const wrong=await env.driver.observeChat({lane_id:lane,chat_id:"foreign-chat",local_only:true});
    assert.equal(wrong.state,"unknown");
    assert.equal(wrong.assistant_text,undefined);
    const ms=k=>+(phases[k]-phases.admit).toFixed(3);
    rows.push({worker:warm?"warm-renderer":"new-renderer",input:resume?"resume":"fresh",
      prompt_sha256:hash(prompt),answer_sha256:hash(result.assistant_text),progress_ms:ms("progress"),
      answer_ms:ms("answer"),complete_ms:ms("complete"),rest_calls:after.rest_fetch_calls-before.rest_fetch_calls,
      native_start_calls:1,claimed_display:false});
  }
  console.log("PROVIDER_PHASE_SYNTHETIC",JSON.stringify(rows));
});

test("extended control operations cover connectors, chats, projects, dots, memories, automations, settings, and sanitized files library", async () => {
  const calls = [];
  let time = Date.now();
  const env = createMockEnv({
    now: () => time,
    afterBackendCall: () => { time += 5000; },
    electron: true,
    nativeIdentity: () => ({ id: "acc-1", userId: "usr-1" }),
    nativeGuard: () => "acc-1",
    apiMap: {
      "GET /backend-api/accounts/check/v4-2023-04-27": {
        status: 200,
        body: {
          accounts: { "acc-1": { account: { account_id: "acc-1", name: "Personal", is_deactivated: false }, can_access_with_session: true } },
          account_ordering: ["acc-1"],
        },
      },
      "GET /backend-api/aip/connectors/asdk_1/link": { status: 200, body: { link: { id: "link_1", auth_status: "ACTIVE" } } },
      "DELETE /backend-api/aip/connectors/links/link_1": { status: 200, body: () => { calls.push(["unlink", "link_1"]); return { ok: true }; } },
      "DELETE /backend-api/aip/connectors/asdk_1": { status: 200, body: () => { calls.push(["delete", "asdk_1"]); return { ok: true }; } },
      "PATCH /backend-api/aip/connectors/asdk_1/name": { status: 200, body: (opts) => { calls.push(["conn_name", JSON.parse(opts.body)]); return { ok: true }; } },
      "PATCH /backend-api/aip/connectors/asdk_1/description": { status: 200, body: (opts) => { calls.push(["conn_desc", JSON.parse(opts.body)]); return { ok: true }; } },
      "PATCH /backend-api/aip/connectors/links/link_1": { status: 200, body: (opts) => { calls.push(["conn_priv", JSON.parse(opts.body)]); return { ok: true }; } },
      "GET /backend-api/aip/connectors/asdk_1/actions?discover_tools=true&link_id=link_1": { status: 200, body: { dynamic_tools: true, actions: [{ name: "ping" }] } },
      "GET /backend-api/conversations/search?query=hello": { status: 200, body: { items: [{ conversation_id: "c-1", title: "Hello" }], cursor: null } },
      "PATCH /backend-api/conversation/c-1": { status: 200, body: (opts) => { calls.push(["patch_chat", JSON.parse(opts.body)]); return { success: true }; } },
      "DELETE /backend-api/conversation/id/c-1?delete_generated_artifacts=true&delete_uploaded_artifacts=true": { status: 200, body: { success: true } },
      "POST /backend-api/conversation/new_branch": { status: 200, body: (opts) => { calls.push(["branch", JSON.parse(opts.body)]); return { conversation: { conversation_id: "c-branch", title: "Fork" } }; } },
      "GET /backend-api/conversations/c-1/files?limit=50": { status: 200, body: { items: [{ file_id: "f-1", download_url: "https://secret.example/sig" }] } },
      "POST /backend-api/conversation/c-1/lock": { status: 200, body: { success: true } },
      "PATCH /backend-api/projects/g-p-1": { status: 200, body: (opts) => { calls.push(["patch_proj", JSON.parse(opts.body)]); return { id: "g-p-1" }; } },
      "DELETE /backend-api/gizmos/g-p-1": { status: 200, body: { ok: true } },
      "POST /backend-api/projects/conversation-memberships": { status: 200, body: { project_ids: { "c-1": "g-p-1" } } },
      "GET /backend-api/projects/g-p-1/files": { status: 200, body: { files: [{ id: "pf-1", content_url: "https://secret.example/pf" }] } },
      "GET /backend-api/tbo/primary": { status: 200, body: { profile: { id: "dot-1", display_name: "MyDot", password: "LEAK" } } },
      "POST /backend-api/tbo/dot-1/runtime/pause": { status: 200, body: { status: "applied", thread_id: "t-1" } },
      "POST /backend-api/messaging/dots/dot-1/dm": { status: 200, body: { id: "room-1" } },
      "POST /backend-api/messaging/rooms/room-1/messages": { status: 200, body: (opts) => { calls.push(["room_send", JSON.parse(opts.body)]); return { id: "m-1" }; } },
      "GET /backend-api/memories?include_memory_entries=true": { status: 200, body: { memories: [{ id: "mem-1", content: "likes rust" }] } },
      "DELETE /backend-api/memories/mem-1": { status: 200, body: { success: true } },
      "GET /backend-api/user_system_messages": { status: 200, body: { about_user_message: "dev", enabled: true } },
      "PATCH /backend-api/user_system_messages": { status: 200, body: (opts) => { calls.push(["instr", JSON.parse(opts.body)]); return { about_user_message: "rust dev", enabled: true }; } },
      "GET /backend-api/automations?limit=25": { status: 200, body: { items: [{ id: "auto-1" }], cursor: null } },
      "POST /backend-api/automations/set_status": { status: 200, body: (opts) => { calls.push(["auto_status", JSON.parse(opts.body)]); return { id: "auto-1", is_enabled: false }; } },
      "GET /backend-api/settings/user": { status: 200, body: { theme: "dark", access_token: "SHOULD_STRIP" } },
      "PATCH /backend-api/settings/user_last_used_model_config?model_slug=auto&thinking_effort=high": { status: 200, body: { success: true } },
      "GET /backend-api/files/library/nodes?include_files=true": { status: 200, body: { items: [{ id: "lf-1", kind: "file", download_url: "https://signed.example/1" }] } },
      "POST /backend-api/files/library/files/inline-content": { status: 200, body: (opts) => { calls.push(["inline", JSON.parse(opts.body)]); return { id: "lf-new", content_url: "https://signed.example/new" }; } },
      "GET /backend-api/files/library/storage/usage": { status: 200, body: { used_bytes: 1234 } },
    },
  });

  const unlinkRes = await env.driver.deleteConnector({ connector_id: "asdk_1", unlink_only: true });
  assert.equal(unlinkRes.state, "ok");
  assert.equal(unlinkRes.mode, "unlink");
  assert.equal(unlinkRes.deleted, false);

  const delRes = await env.driver.deleteConnector({ connector_id: "asdk_1" });
  assert.equal(delRes.state, "ok");
  assert.equal(delRes.mode, "delete");
  assert.equal(delRes.deleted, true);

  const updConn = await env.driver.updateConnector({ connector_id: "asdk_1", name: "Renamed", description: "Desc", apps_privacy_control: { mode: "ask" } });
  assert.equal(updConn.state, "ok");
  assert.deepEqual([...updConn.updated], ["name", "description", "apps_privacy_control"]);

  const acts = await env.driver.connectorActions({ connector_id: "asdk_1" });
  assert.equal(acts.state, "ok");
  assert.equal(acts.actions.length, 1);

  assert.equal((await env.driver.searchChats({ query: "hello" })).items.length, 1);
  assert.equal((await env.driver.updateChat({ chat_id: "c-1", archived: true, project_id: null })).state, "ok");
  assert.equal((await env.driver.deleteChat({ chat_id: "c-1", delete_artifacts: true })).deleted, true);
  assert.equal((await env.driver.branchChat({ chat_id: "c-1", message_id: "m-1" })).new_chat_id, "c-branch");
  const cFiles = await env.driver.listChatFiles({ chat_id: "c-1" });
  assert.equal(cFiles.items[0].download_url, undefined);
  assert.equal((await env.driver.lockChat({ chat_id: "c-1", locked: true })).locked, true);

  assert.equal((await env.driver.updateProject({ project_id: "g-p-1", name: "P2" })).state, "ok");
  assert.equal((await env.driver.deleteProject({ project_id: "g-p-1" })).deleted, true);
  assert.equal((await env.driver.projectMemberships({ chat_ids: ["c-1"] })).project_ids["c-1"], "g-p-1");
  const pFiles = await env.driver.listProjectFiles({ project_id: "g-p-1" });
  assert.equal(pFiles.files[0].content_url, undefined);

  const dot = await env.driver.dotPrimary({});
  assert.equal(dot.primary.profile.id, "dot-1");
  assert.equal(dot.primary.profile.password, undefined);
  assert.equal((await env.driver.dotRuntime({ dot_id: "dot-1", action: "pause" })).state, "ok");
  assert.equal((await env.driver.dotDm({ dot_id: "dot-1", text: "hi dot" })).room_id, "room-1");

  assert.equal((await env.driver.listMemories({})).memories.length, 1);
  assert.equal((await env.driver.deleteMemory({ memory_id: "mem-1" })).deleted, true);
  assert.equal((await env.driver.getInstructions({})).instructions.enabled, true);
  assert.equal((await env.driver.updateInstructions({ about_user_message: "rust dev" })).state, "ok");
  assert.equal((await env.driver.listAutomations({})).items.length, 1);
  assert.equal((await env.driver.manageAutomation({ action: "set_status", automation_id: "auto-1", is_enabled: false })).state, "ok");

  const settings = await env.driver.getUserSettings({});
  assert.equal(settings.settings.theme, "dark");
  assert.equal(settings.settings.access_token, undefined);
  assert.equal((await env.driver.setDefaultModel({ model_slug: "auto", thinking_effort: "high" })).state, "ok");

  const lib = await env.driver.libraryList({});
  assert.equal(lib.items[0].download_url, undefined);
  const created = await env.driver.libraryWriteInline({ file_name: "note.md", content: "# hi" });
  assert.equal(created.file.id, "lf-new");
  assert.equal(created.file.content_url, undefined);
  assert.equal((await env.driver.libraryStorage({})).usage.used_bytes, 1234);
  assert.ok(calls.some(([k, v]) => k === "patch_chat" && v.is_archived === true && v.gizmo_id === ""));
});

test("listConnectors tunnel_id and tunnel_only filters minimize backend reads and stop early on match", async () => {
  const fetched = [];
  let time = Date.now();
  const env = createMockEnv({
    now: () => time,
    afterBackendCall: () => { time += 5000; },
    electron: true,
    nativeIdentity: () => ({ id: "acc-1", userId: "usr-1" }),
    nativeGuard: () => "acc-1",
    apiMap: {
      "GET /backend-api/accounts/check/v4-2023-04-27": {
        status: 200,
        body: {
          accounts: { "acc-1": { account: { account_id: "acc-1", name: "Personal", is_deactivated: false }, can_access_with_session: true } },
          account_ordering: ["acc-1"],
        },
      },
      "POST /backend-api/aip/connectors/links/list_accessible": {
        status: 200,
        body: {
          links: [
            { id: "l-builtin", connector_id: "connector_openai_browser", name: "Browser", auth_type: "NONE", auth_status: "ACTIVE" },
            { id: "l-oauth", connector_id: "asdk_app_oauth1", name: "OAuthApp", auth_type: "OAUTH", auth_status: "ACTIVE" },
            { id: "l-target", connector_id: "asdk_app_target", name: "TermuxChatGPT", auth_type: "NONE", auth_status: "ACTIVE" },
            { id: "l-other", connector_id: "asdk_app_other", name: "TermuxShell", auth_type: "NONE", auth_status: "ACTIVE" },
          ],
        },
      },
      "GET /backend-api/aip/connectors/asdk_app_target?include_actions=false": {
        status: 200,
        body: () => {
          fetched.push("asdk_app_target");
          return { id: "asdk_app_target", name: "TermuxChatGPT", tunnel_id: "tunnel_6b03b79fb46c8191b907d4391d0a4f06" };
        },
      },
      "GET /backend-api/aip/connectors/asdk_app_other?include_actions=false": {
        status: 200,
        body: () => {
          fetched.push("asdk_app_other");
          return { id: "asdk_app_other", name: "TermuxShell", tunnel_id: "tunnel_6b03b77cf8bc8191b405430734cc50f7" };
        },
      },
      "GET /backend-api/aip/connectors/asdk_app_oauth1?include_actions=false": {
        status: 200,
        body: () => {
          fetched.push("asdk_app_oauth1");
          return { id: "asdk_app_oauth1", name: "OAuthApp", tunnel_id: null };
        },
      },
    },
  });

  const targeted = await env.driver.listConnectors({
    tunnel_id: "tunnel_6b03b79fb46c8191b907d4391d0a4f06",
    include_actions: false,
  });
  assert.equal(targeted.state, "ok");
  assert.equal(targeted.connectors.length, 1);
  assert.equal(targeted.connectors[0].id, "asdk_app_target");
  // Stopped immediately after matching the first NONE-auth asdk_app_ without fetching others or built-ins.
  assert.deepEqual(fetched, ["asdk_app_target"]);

  fetched.length = 0;
  const onlyTunnels = await env.driver.listConnectors({
    tunnel_only: true,
    include_actions: false,
  });
  assert.equal(onlyTunnels.state, "ok");
  assert.equal(onlyTunnels.connectors.length, 2);
  assert.ok(!fetched.includes("connector_openai_browser"));
});

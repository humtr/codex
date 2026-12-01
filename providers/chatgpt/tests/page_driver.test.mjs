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

// Explicit raw AppHost-shaped fixture. No requested slug is used to
// manufacture eligibility; tests can override either scope independently.
const modelQuery = (gizmo = false) => "/models?iim=false&include_icons=false&is_gizmo=" + gizmo;
const effortList = (...values) => values.map(thinking_effort => ({ thinking_effort }));
const choice = (model_slug, lane, thinking_effort = null, preset_type = "available") =>
  ({model_slug, lane, thinking_effort, preset_type});
function fixtureCatalog() {
  return {
    models: [
      {slug:"gpt-6-2-thinking", title:"GPT-6.2 Thinking", reasoning_type:"reasoning",
        thinking_efforts:effortList("min","standard","extended","xhigh","max"), default_thinking_effort:"standard"},
      {slug:"gpt-6-2-instant",title:"GPT-6.2 Instant",reasoning_type:"none"},
      {slug:"auto",title:"Auto",reasoning_type:"auto"},
      {slug:"gpt-5-6",title:"GPT-5.6",max_tokens:128000,reasoning_type:"none"},
      {slug:"gpt-5-6-thinking",title:"GPT-5.6 Thinking",reasoning_type:"reasoning",
        thinking_efforts:effortList("min","standard","max"),default_thinking_effort:"standard"},
      {slug:"gpt-5-6-instant",title:"GPT-5.6 Instant",reasoning_type:"none"},
      {slug:"gpt-hidden-thinking",title:"Hidden",tags:["hidden"],reasoning_type:"reasoning",
        thinking_efforts:effortList("max")},
    ],
    versions:[
      {id:"latest",slugs:["gpt-6-2-thinking","gpt-6-2-instant","auto","gpt-hidden-thinking"],
        intelligence_presets:[choice("gpt-6-2-thinking","thinking","max"),choice("gpt-6-2-instant","instant"),choice("auto","auto"),choice("gpt-hidden-thinking","thinking","max")]},
      {id:"older",slugs:["gpt-5-6","gpt-5-6-thinking","gpt-5-6-instant"],
        intelligence_presets:[choice("gpt-5-6","instant"),choice("gpt-5-6-thinking","thinking","max"),choice("gpt-5-6-instant","instant")]},
    ],
    categories:[],slider_settings:[],
  };
}
function snapshot(head, project = null) {
  return {current_node:head, gizmo_id:project, mapping:{[head]:{parent:null,
    message:{id:head,author:{role:"assistant"},content:{content_type:"text",parts:["Fixture"]}}}}};
}

function createMockEnv({ url = "https://chatgpt.com/c/conv-12345678", apiMap = {}, completionBehavior, stopBehavior, localFunctionSubmit, now = Date.now, timers = {setTimeout,clearTimeout}, afterBackendCall = () => {}, catalog = fixtureCatalog(), preparationAck = (event,ack)=>ack(true) } = {}) {
  const startCalls = [];
  const cancelCalls = [];
  const stopCalls = [];
  const streamUpdates = [];

  const mockCompletionClient = {
    scope: { get: () => mockCompletionClient },
    async startCompletionStream(args) {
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
      const event=JSON.parse(data);streamUpdates.push(event);
      if(event.kind==="native_prepared") preparationAck(event,ok=>
        sandbox.__termuxChatGptDriver.ackNativePreparation({lane_id:event.lane_id,nonce:event.nonce,ok}));
    },
    fetch: async (reqUrl, opts = {}) => {
      afterBackendCall(reqUrl, opts);
      const key = `${(opts.method || "GET").toUpperCase()} ${reqUrl}`;
      const modelRequest = [modelQuery(), modelQuery(true)].some(p => reqUrl === "/backend-api" + p);
      const hit = apiMap[key] || apiMap[reqUrl] ||
        (modelRequest && catalog ? {status:200,body:catalog} : null);
      if (!hit) {
        return { ok: false, status: 404, text: async () => JSON.stringify({ error: "not_found" }) };
      }
      const status=typeof hit.status==="function" ? hit.status() : hit.status;
      const body = typeof hit.body === "function" ? await hit.body(opts) : hit.body;
      return {
        ok: status >= 200 && status < 300,
        status,
        text: async () => (typeof body === "string" ? body : JSON.stringify(body)),
      };
    },
    setTimeout: timers.setTimeout,
    clearTimeout: timers.clearTimeout,
    performance: {now},
    AbortController,
    Intl,
    URL,
    Date: class extends Date { static now() { return now(); } },
    TextEncoder,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(DRIVER_SRC, sandbox);
  return { driver: sandbox.__termuxChatGptDriver, startCalls, cancelCalls, stopCalls, streamUpdates };
}

// Only fixture clocks/timers are controlled; production budget code runs intact.
function controlledClock() {
  let time=100_000,next=0;
  const pending=new Map(),scheduled=[];
  return {
    now:()=>time,
    elapse(ms){time+=ms;},
    setTimeout(fn,delay){
      const id=++next;
      pending.set(id,{at:time+delay,fn});scheduled.push({at:time,delay});return id;
    },
    clearTimeout(id){pending.delete(id);},
    scheduled,
    pending(){return [...pending].map(([id,x])=>({id,remaining:x.at-time}));},
    async drain(){await new Promise(setImmediate);},
    async advance(ms){
      time+=ms;
      for(;;){
        const due=[...pending].filter(([,x])=>x.at<=time).sort((a,b)=>a[1].at-b[1].at||a[0]-b[0]);
        if(!due.length)break;
        for(const [id,x] of due){if(pending.delete(id))x.fn();}
        await new Promise(setImmediate);
      }
    },
  };
}

function coldProjectFixture({latency=0,holdAck=false}={}) {
  const clock=controlledClock(),trace=[];
  const account="cold-account",user="cold-user",project="g-p-cold",chat="cold-chat",head="cold-head";
  const state={account,user,project,head,meStatus:200,directAccount:false};
  let acknowledge;
  const env=createMockEnv({now:clock.now,timers:clock,
    apiMap:{
      "GET /backend-api/me":{status:()=>state.meStatus,
        body:()=>({id:state.user,...(state.directAccount?{account_id:state.account}:{})})},
      "GET /backend-api/accounts/check/v4-2023-04-27":{status:200,
        body:{accounts:{[account]:{account:{account_id:account}}},account_ordering:[account]}},
      [`GET /backend-api/gizmos/${project}`]:{status:200,
        body:{gizmo:{gizmo:{id:project,display:{name:"Owned cold fixture"}}}}},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:()=>snapshot(state.head,state.project)},
      [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:{status:"COMPLETE"}},
    },
    afterBackendCall(url,opts){
      trace.push({kind:"fetch",url,time:clock.now(),account:opts.headers?.["X-OpenAI-Expected-Account-Id"]??null});
      clock.elapse(latency);
    },
    preparationAck(event,ack){
      trace.push({kind:"prepared",time:clock.now(),event,starts:env.startCalls.length});
      acknowledge=ok=>{trace.push({kind:"ack",ok,time:clock.now()});ack(ok);};
      if(!holdAck)acknowledge(true);
    },
    completionBehavior(args){
      trace.push({kind:"start",time:clock.now()});
      args.onUpdate({type:"message",conversationId:chat,message:{id:"cold-answer",author:{role:"assistant"},
        recipient:"all",channel:"final",status:"finished_successfully",content:{content_type:"text",parts:["Owned fixture answer"]}}});
      args.onComplete({reason:"done"});return {streamRequestId:"cold-stream"};
    },
  });
  const pins={expected_account_id:account,expected_user_id:user};
  const request={...pins,project_id:project,strict_project:true,chat_id:chat,frozen_original_parent:true,
    lane_id:"cold-lane",owner_receipt_nonce:"cold-nonce",model:"gpt-6-2-thinking",reasoning_effort:"max",wait_ms:1000,
    native_candidate:{parent_message_id:head,messages:[
      {id:"quoted",role:"developer",hidden:true,parts:["Historical nonacting context"]},
      {id:"current",role:"user",parts:["Only this fresh input is active"]},
      {id:"guide",role:"developer",one_turn:true,parts:["Current guidance"]},
    ]}};
  return {clock,trace,env,state,request,account,project,chat,head,
    acknowledge:ok=>acknowledge(ok),
    prepare:()=>env.driver.readProject({...pins,project_id:project,metadata_only:true}),
    metered:()=>trace.filter(x=>x.kind==="fetch"&&!x.url.endsWith("/me")),
  };
}

test("page_driver status, chats, linear branch read (no private thoughts), projects, project send, and tool callback parsing", async () => {
  let time = Date.now(), currentTitle = "Demo Chat";
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: { id: "u1", account_id: "acc-1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
      },
      "GET /backend-api/conversations?offset=0&limit=20&order=updated&is_archived=false": {
        status: 200,
        body: { total: 2, items: [{ id: "conv-12345678", title: "Demo Chat", create_time: 100, update_time: 200 }] },
      },
      "GET /backend-api/conversation/conv-12345678/stream_status": {status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/conv-12345678": {
        status: 200,
        body: () => ({
          title: currentTitle,
          gizmo_id: "g-p-1",
          current_node: "n3",
          mapping: {
            n1: { parent: null, message: { id: "m1", author: { role: "user" }, content: { content_type: "text", parts: ["Hi"] } } },
            n2: { parent: "n1", message: { id: "m2", author: { role: "assistant" }, content: { content_type: "thoughts", parts: ["PRIVATE_THOUGHT_MUST_NOT_LEAK"] } } },
            hiddenUser:{parent:"n2",message:{id:"hu",author:{role:"user"},metadata:{is_visually_hidden_from_conversation:true},content:{content_type:"text",parts:["HIDDEN_USER"]}}},
            hiddenAssistant:{parent:"hiddenUser",message:{id:"ha",author:{role:"assistant"},metadata:{is_user_visible:false},content:{content_type:"text",parts:["HIDDEN_ASSISTANT"]}}},
            raw:{parent:"hiddenAssistant",message:{id:"raw",author:{role:"assistant"},channel:"analysis",content:{content_type:"text",parts:["RAW_ANALYSIS"]}}},
            developer:{parent:"raw",message:{id:"dev",author:{role:"developer"},content:{content_type:"text",parts:["DEVELOPER_CONTEXT"]}}},
            tool:{parent:"developer",message:{id:"tool",author:{role:"tool"},content:{content_type:"text",parts:["TOOL_RESULT"]}}},
            n3: {
              parent: "tool",
              message: {
                id: "m3",
                author: { role: "assistant" },
                content: { content_type: "text", parts: ["Earlier reply"] },
              },
            },
          },
        }),
      },
      "PATCH /backend-api/conversation/conv-12345678": {status:200,body:opts=>{
        assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acc-1");
        currentTitle=JSON.parse(opts.body).title;
        return {success:true};
      }},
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
  const older = st.models.find(m => m.slug === "gpt-5-6");
  assert.equal(older.title, "GPT-5.6");
  assert.equal(older.description, null);
  assert.equal(older.max_tokens, 128000);
  assert.deepEqual(Array.from(older.tags), []);
  assert.equal(st.model_authority.latest.model, "gpt-6-2-thinking");
  assert.equal(st.model_authority.latest.thinking_effort, "max");

  const list = await driver.listChats({ limit: 20 });
  assert.equal(list.chats.length, 1);
  assert.equal(list.next_cursor, "1");

  const rd = await driver.readChat({ chat_id: "conv-12345678" });
  assert.deepEqual(Array.from(rd.messages,m=>m.id),["m1","m3"]);
  assert.equal(rd.user_turn_count,1);
  assert.equal(rd.current_node,"n3");
  for (const marker of ["PRIVATE_THOUGHT_MUST_NOT_LEAK","HIDDEN_USER","HIDDEN_ASSISTANT","RAW_ANALYSIS","DEVELOPER_CONTEXT","TOOL_RESULT"]) {
    assert.ok(!JSON.stringify(rd).includes(marker),marker);
  }

  const ren = await driver.renameChat({ chat_id: "conv-12345678", title: "New Title",title_attempt_id:"a".repeat(64),title_nonce:"1".repeat(32) });
  assert.equal(ren.state, "ok", JSON.stringify(ren));
  assert.equal(ren.title_verified,true);
  assert.equal(ren.title,"New Title");
  assert.equal(currentTitle,"New Title");

  // The verified rename adds two real reads; refill the shared owner budget
  // before exercising unrelated project operations in this fixed-clock test.
  time += 10_000;
  const projs = await driver.listProjects({});
  assert.equal(projs.projects[0].id, "g-p-1");

  const createdProj = await driver.createProject({ name: "New Proj", instructions: "Goal", expected_account_id:"acc-1", expected_user_id:"u1" });
  assert.equal(createdProj.state, "assigned");
  assert.equal(createdProj.project_id, "g-p-created");
  assert.equal(createdProj.name, "New Proj");

  // Allow read-budget refill after status, listing, and project operations.
  time += 10_000;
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
  assert.deepEqual(Array.from(sent.tool_calls), []);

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
  // Incompatible explicit intent is rejected, never silently dropped.
  const rejected = await driver.sendMessage({
    prompt: "Quick reply", model: "gpt-5-6-instant", reasoning_effort: "medium", wait_ms: 1000,
  });
  assert.equal(rejected.error,"model_selection_unconfirmed");
  assert.equal(startCalls.length,1);
  const instant = await driver.sendMessage({
    prompt: "Quick reply", model: "gpt-5-6-instant", reasoning_effort: "none", wait_ms: 1000,
  });
  assert.equal(instant.state,"settled",JSON.stringify(instant));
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
        body: { id: "u1", account_id: "acc-1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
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
            channel: "final",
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
  assert.equal(first.message_id, null);
  assert.ok(first.lane_id);

  // Concurrent send to the SAME chat_id MUST fail closed with generation_already_active
  const sameChatBusy = await driver.sendMessage({
    chat_id: "conv-live-9",
    prompt: "Duplicate write to same chat",
    wait_ms: 30,
  });
  assert.equal(sameChatBusy.state, "error");
  assert.equal(sameChatBusy.error, "generation_already_active");

  // Concurrent send to a NEW independent chat MUST run in parallel as Lane 2!
  const second = await driver.sendMessage({ prompt: "Long essay B", project_id: "g-p-9", wait_ms: 30 });
  assert.equal(second.state, "in_progress");
  assert.equal(second.generating, true);
  assert.equal(second.chat_id, "conv-live-10");
  assert.equal(second.assistant_text, "");
  assert.equal(second.message_id, null);
  assert.notEqual(second.lane_id, first.lane_id);

  // status() reports both active parallel lanes
  const st = await driver.status();
  assert.equal(st.generating, true);
  assert.equal(st.active_turn_count, 2);
  assert.equal(st.active_turns.length, 2);

  // Both observations retain lane identity and withhold mutable Answer bytes.
  const obs1 = await driver.observeChat({ chat_id: "conv-live-9" });
  const obs2 = await driver.observeChat({ chat_id: "conv-live-10" });
  assert.equal(obs1.state, "in_progress");
  assert.equal(obs1.assistant_text, "");
  assert.equal(obs2.state, "in_progress");
  assert.equal(obs2.assistant_text, "");

  // Targeted stopGeneration({ chat_id: "conv-live-9" }) stops ONLY Lane 1, keeping Lane 2 alive!
  const stopped1 = await driver.stopGeneration({ chat_id: "conv-live-9" });
  assert.equal(stopped1.state, "stopped");
  assert.equal(stopped1.stopped, true);
  assert.equal(stopped1.chat_id, "conv-live-9");
  assert.equal(stopped1.remaining_active_count, 1);
  assert.deepEqual(cancelCalls, ["stream-live-1"]);
  assert.equal(stopCalls.length, 1);
  assert.equal(stopCalls[0].body.conversation_id, "conv-live-9");

  // Lane 2 is STILL generating undisturbed
  const obs2After = await driver.observeChat({ chat_id: "conv-live-10" });
  assert.equal(obs2After.state, "in_progress");
  assert.equal(obs2After.assistant_text, "");

  // Stop remaining lane via lane_id
  const stopped2 = await driver.stopGeneration({ lane_id: second.lane_id });
  assert.equal(stopped2.state, "stopped");
  assert.equal(stopped2.stopped, true);
  assert.equal(stopped2.remaining_active_count, 0);
  assert.deepEqual(cancelCalls, ["stream-live-1", "stream-live-2"]);
  assert.equal(stopCalls[1].body.conversation_id, "conv-live-10");
});

// The installed renderer's passive service-owner module exposes these named
// getters/setters. Module IDs and local variable names are deliberately unrelated
// to the installed bundle. Only the app's fixture boot calls either setter.
function appServiceOwnerModule(_module, exports, require) {
  let host, services;
  require.r(exports);
  require.d(exports, {appHost: () => host, appServices: () => services}, {
    setAppHost: value => { host = value; },
    setAppServices: value => { services = value; },
  });
}

function createAppHostEnv(routes, {clock = null, available = true, ambiguous = false, ownerFactory = appServiceOwnerModule, cleanup = {}} = {}) {
  const seenRequests = [], cancelled = [], requestDisposed = [], resultDisposed = [], required = [];
  let nextId = 0, sharedDisposed = 0, moduleScans = 0;
  const service = {
    fetch(id, init) {
      seenRequests.push({id, ...init});
      const hit = routes[`${init.method} ${init.url}`] || {status: 404, body: {error: "not_found"}};
      const request = Promise.resolve().then(async () => {
        const value = hit.run ? await hit.run(init, id) : {
          response: new Response(typeof hit.body === "string" ? hit.body : JSON.stringify(hit.body),
            {status: hit.status, headers: hit.headers}),
        };
        value[Symbol.dispose] = () => { resultDisposed.push(id); cleanup.result?.(id); };
        return value;
      });
      request[Symbol.dispose] = () => { requestDisposed.push(id); cleanup.request?.(id); };
      return request;
    },
    cancel(id) { cancelled.push(id); return cleanup.cancel?.(id) ?? Promise.resolve(); },
    [Symbol.dispose]() { sharedDisposed++; throw new Error("shared service was disposed"); },
  };
  const modules = {
    "fixture-owner-renamed-47": ownerFactory,
    // A consumer mentions every name but defines none of the owner exports.
    // Requiring it would wrongly initialize another application subsystem.
    "unrelated-consumer": function () {
      throw new Error("do not require appHost appServices setAppHost setAppServices httpFetch consumer");
    },
  };
  if (ambiguous) modules["second-owner"] = appServiceOwnerModule;
  const cache = new Map();
  function require(id) {
    required.push(id);
    if (!cache.has(id)) {
      const exports = {};
      modules[id]({exports}, exports, require);
      cache.set(id, exports);
    }
    return cache.get(id);
  }
  require.m = new Proxy(modules, {ownKeys(target) { moduleScans++; return Reflect.ownKeys(target); }});
  require.r = () => {};
  require.d = (exports, getters, methods = {}) => {
    for (const [name, get] of Object.entries(getters)) Object.defineProperty(exports, name, {get});
    Object.assign(exports, methods);
  };
  const owner = require("fixture-owner-renamed-47");
  const services = {httpFetch: service, [Symbol.dispose]() { throw new Error("shared app services disposed"); }};
  owner.setAppHost({});
  if (available) owner.setAppServices(services);
  required.length = 0;
  const sandbox = {
    location: new URL("app://-/index.html"),
    window: {location: new URL("app://-/index.html"), postMessage() { throw new Error("parallel RPC port"); }},
    document: {querySelector: () => null, querySelectorAll: () => [], getElementById: () => null},
    MessageChannel: class { constructor() { throw new Error("parallel MessageChannel"); } },
    fetch: async () => { throw new Error("parallel fetch transport"); },
    __termuxWebpackRequire: require,
    crypto: {randomUUID: () => `http-request-${++nextId}`},
    TextEncoder, TextDecoder, Uint8Array, ArrayBuffer, Symbol,
    setTimeout: clock?.setTimeout || setTimeout, clearTimeout: clock?.clearTimeout || clearTimeout,
    performance: {now: clock?.now || Date.now},
    Date: class extends Date { static now() { return clock?.now() ?? Date.now(); } },
    Intl, URL,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(DRIVER_SRC, sandbox);
  return {
    driver: sandbox.__termuxChatGptDriver, owner, service, services, modules,
    seenRequests, cancelled, requestDisposed, resultDisposed, required,
    sharedDisposed: () => sharedDisposed, moduleScans: () => moduleScans,
  };
}

const appMe = {id: "u-electron", account_id: "acc-e1", name: "Desktop User",
  orgs: {data: [{id: "acc-e1", title: "Plus", is_personal: true}]}};

test("app-owned httpFetch preserves account headers, JSON, HTTP errors and Retry-After", async () => {
  const routes = {
    "GET /me": {status: 200, body: appMe},
    ["GET " + modelQuery()]: {status: 200, body: fixtureCatalog()},
    "GET /conversations?offset=0&limit=5&order=updated&is_archived=false": {
      status: 200, body: {total: 1, items: [{id: "c-el-1", title: "App Chat"}]},
    },
    "POST /projects": {status: 200, body: {id: "g-new", name: "New Project"}},
  };
  const env = createAppHostEnv(routes);
  const st = await env.driver.status();
  assert.equal(st.transport, "app_host_http_fetch");
  assert.equal(st.auth_state, "authenticated");
  assert.equal(st.account.id, "u-electron");
  assert.equal(st.models[0].slug, "gpt-6-2-thinking");
  assert.equal(env.seenRequests[0].headers["X-OpenAI-Attach-Auth"], "1");
  assert.equal(env.seenRequests[1].headers["X-OpenAI-Expected-Account-Id"], "acc-e1");
  assert.equal(env.seenRequests[0].returnErrorResponse, true);
  const chats = await env.driver.listChats({limit: 5});
  assert.equal(chats.chats[0].id, "c-el-1");
  const project = await env.driver.createProject({name: "New Project", instructions: "Preserve this",
    expected_account_id: "acc-e1", expected_user_id: "u-electron"});
  assert.equal(project.state, "assigned");
  assert.equal(project.project_id, "g-new");
  const post = env.seenRequests.find(x => x.method === "POST");
  assert.equal(post.headers["Content-Type"], "application/json");
  assert.equal(post.headers["X-OpenAI-Expected-Account-Id"], "acc-e1");
  assert.deepEqual(JSON.parse(post.body), {name: "New Project", instructions: "Preserve this"});
  routes["GET /me"] = {status: 429, body: {error: "rate_limited"}, headers: [["Retry-After", "37"]]};
  const limited = await env.driver.status({account_only: true});
  assert.equal(limited.retry_after, "37");
  const before = env.seenRequests.length;
  const cooldown = await env.driver.listChats();
  assert.equal(cooldown.retry_after, "37");
  assert.equal(env.seenRequests.length, before);
  assert.deepEqual(env.cancelled, env.seenRequests.map(x => x.id));
  assert.deepEqual(env.requestDisposed, env.cancelled);
  assert.deepEqual(env.resultDisposed, env.cancelled);
  assert.equal(env.sharedDisposed(), 0);
  assert.deepEqual(env.required, ["fixture-owner-renamed-47"]);
  assert.equal(env.moduleScans(), 1);
});

test("app-owned httpFetch observes current service readiness and replacement without an extra connection", async () => {
  const env = createAppHostEnv({"GET /me": {status: 200, body: appMe}}, {available: false});
  const unavailable = await env.driver.status({account_only: true});
  assert.match(unavailable.backend_error, /app_host_http_service_unavailable/);
  assert.equal(env.seenRequests.length, 0);
  assert.equal(env.moduleScans(), 1);
  env.owner.setAppServices(env.services);
  assert.equal((await env.driver.status({account_only: true})).auth_state, "authenticated");
  assert.equal(env.moduleScans(), 2);
  const replacement = createAppHostEnv({"GET /me": {status: 200, body: {...appMe, id: "replacement-user"}}});
  env.owner.setAppServices(replacement.services);
  assert.equal((await env.driver.status({account_only: true})).account.id, "replacement-user");
  assert.equal(env.seenRequests.length, 1);
  assert.equal(replacement.seenRequests.length, 1);
  assert.equal(env.moduleScans(), 2);
  assert.equal(env.sharedDisposed() + replacement.sharedDisposed(), 0);
});

test("app-owned httpFetch refuses ambiguous or absent named owners without invoking a transport", async () => {
  for (const ambiguous of [false, true]) {
    const env = createAppHostEnv({"GET /me": {status: 200, body: appMe}}, {ambiguous});
    if (!ambiguous) delete env.modules["fixture-owner-renamed-47"];
    const st = await env.driver.status({account_only: true});
    assert.match(st.backend_error, /app_host_http_service_unavailable/);
    assert.equal(env.seenRequests.length, 0);
    assert.deepEqual(env.required, []);
    assert.deepEqual(env.cancelled, []);
    assert.equal(env.moduleScans(), 1);
    if (ambiguous) delete env.modules["second-owner"];
    else env.modules["fixture-owner-renamed-47"] = appServiceOwnerModule;
    assert.equal((await env.driver.status({account_only: true})).auth_state, "authenticated");
    assert.equal(env.moduleScans(), 2);
    assert.equal((await env.driver.status({account_only: true})).auth_state, "authenticated");
    assert.equal(env.moduleScans(), 2);
  }
});

test("app-owned httpFetch bounds streamed UTF-8 bytes and disposes only its request", async () => {
  let bodyCancelled = 0;
  const routes = {"GET /me": {run: () => ({response: new Response(new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('"' + "한".repeat(3 * 1024 * 1024)));
    },
    cancel() { bodyCancelled++; },
  }))})}};
  const env = createAppHostEnv(routes);
  const oversized = await env.driver.status({account_only: true});
  assert.match(oversized.backend_error, /response_too_large/);
  assert.equal(bodyCancelled, 1);
  assert.equal(env.cancelled.length, 1);
  assert.equal(env.requestDisposed.length, 1);
  assert.equal(env.resultDisposed.length, 1);
  routes["GET /me"] = {status: 200, body: appMe};
  assert.equal((await env.driver.status({account_only: true})).auth_state, "authenticated");
  assert.equal(env.sharedDisposed(), 0);
});

test("app-owned httpFetch cancels only a timed-out request while another request completes", async () => {
  const clock = controlledClock();
  let calls = 0;
  const env = createAppHostEnv({"GET /me": {run: () => ++calls === 1
    ? new Promise(() => {}) : {response: new Response(JSON.stringify(appMe))}}}, {clock});
  const stalled = env.driver.status({account_only: true});
  await clock.drain();
  const completed = await env.driver.status({account_only: true});
  assert.equal(completed.auth_state, "authenticated");
  assert.deepEqual(env.cancelled, ["http-request-2"]);
  await clock.advance(14999);
  assert.deepEqual(env.cancelled, ["http-request-2"]);
  await clock.advance(1);
  assert.match((await stalled).backend_error, /app_host_fetch_timeout/);
  assert.deepEqual(env.cancelled, ["http-request-2", "http-request-1"]);
  assert.deepEqual(env.requestDisposed, env.cancelled);
  assert.deepEqual(env.resultDisposed, ["http-request-2"]);
  assert.equal(clock.pending().length, 0);
  assert.equal(env.sharedDisposed(), 0);
});

test("app-owned httpFetch bounds a stalled body and retains HTTP error-result semantics", async () => {
  const clock = controlledClock();
  let bodyCancelled = 0;
  const routes = {"GET /me": {run: () => ({response: new Response(new ReadableStream({
    start(controller) { controller.enqueue(new TextEncoder().encode('{"id":')); },
    cancel() { bodyCancelled++; },
  }))})}};
  const env = createAppHostEnv(routes, {clock});
  const stalled = env.driver.status({account_only: true});
  await clock.drain();
  await clock.advance(15000);
  assert.match((await stalled).backend_error, /app_host_body_timeout/);
  assert.equal(bodyCancelled, 1);
  assert.deepEqual(env.requestDisposed, ["http-request-1"]);
  assert.deepEqual(env.resultDisposed, ["http-request-1"]);
  routes["GET /me"] = {run: () => ({responseType: "error", responseStatus: 403,
    error: "denied", errorCode: "auth-denied"})};
  assert.equal((await env.driver.status({account_only: true})).auth_state, "login_required");
  assert.deepEqual(env.requestDisposed, ["http-request-1", "http-request-2"]);
  assert.deepEqual(env.resultDisposed, env.requestDisposed);
  assert.equal(clock.pending().length, 0);
});

test("app-owned httpFetch does not turn a POST timeout into pre-effect proof or replay", async () => {
  const clock = controlledClock();
  const env = createAppHostEnv({"GET /me": {status: 200, body: appMe},
    "POST /projects": {run: () => new Promise(() => {})}}, {clock});
  const creation = env.driver.createProject({name: "Uncertain", expected_account_id: "acc-e1",
    expected_user_id: "u-electron"});
  await clock.drain();
  assert.equal(env.seenRequests.filter(x => x.method === "POST").length, 1);
  await clock.advance(15000);
  const result = await creation;
  assert.equal(result.state, "error");
  assert.match(result.detail, /app_host_fetch_timeout/);
  assert.notEqual(result.pre_dispatch, true);
  assert.notEqual(result.pre_effect, true);
  assert.equal(env.seenRequests.filter(x => x.method === "POST").length, 1);
  assert.deepEqual(env.requestDisposed, env.seenRequests.map(x => x.id));
  assert.equal(env.sharedDisposed(), 0);
});

test("app-owned httpFetch preserves confirmed project assignment when cleanup throws", async () => {
  const failPost = id => { if (id === "http-request-2") throw new Error("request cleanup failed"); };
  const env = createAppHostEnv({"GET /me": {status: 200, body: appMe},
    "POST /projects": {status: 200, body: {id: "g-already-assigned", name: "Confirmed"}}},
    {cleanup: {cancel: failPost, result: failPost, request: failPost}});
  const result = await env.driver.createProject({name: "Confirmed", expected_account_id: "acc-e1",
    expected_user_id: "u-electron"});
  assert.equal(result.state, "assigned");
  assert.equal(result.project_id, "g-already-assigned");
  assert.equal(env.seenRequests.filter(x => x.method === "POST").length, 1);
  // A failing cancellation cannot skip either independently owned disposer.
  assert.deepEqual(env.cancelled, ["http-request-1", "http-request-2"]);
  assert.deepEqual(env.resultDisposed, env.cancelled);
  assert.deepEqual(env.requestDisposed, env.cancelled);
  assert.equal(env.sharedDisposed(), 0);
});

test("app-owned httpFetch preserves its timeout when cleanup throws", async () => {
  const clock = controlledClock();
  const fail = () => { throw new Error("request cleanup failed"); };
  const env = createAppHostEnv({"GET /me": {run: () => new Promise(() => {})}},
    {clock, cleanup: {cancel: fail, request: fail}});
  const request = env.driver.status({account_only: true});
  // Observe rejection too, so the pre-repair counterexample is a settled result.
  const observed = request.then(value => ({value}), error => ({error}));
  await clock.drain();
  await clock.advance(15000);
  const result = await observed;
  assert.equal(result.error, undefined);
  assert.match(result.value.backend_error, /app_host_fetch_timeout/);
  assert.equal(env.seenRequests.length, 1);
  assert.deepEqual(env.cancelled, ["http-request-1"]);
  assert.deepEqual(env.requestDisposed, ["http-request-1"]);
  assert.deepEqual(env.resultDisposed, []);
  assert.equal(clock.pending().length, 0);
  assert.equal(env.sharedDisposed(), 0);
});

test("page_driver does not leak stale text, surfaces MCP progress, observeChat reports async error, and listProjects cursor works", async () => {
  let streamErrCb = null;
  let time = 100_000;
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": {
        status: 200,
        body: { id: "u1", account_id: "acc-1", name: "User", orgs: { data: [{ id: "acc-1", title: "Plus", is_personal: true }] } },
      },
      "GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&cursor=page2": {
        status: 200,
        body: { items: [{ gizmo: { gizmo: { id: "g-p-2", display: { name: "Proj 2" } } } }], cursor: null },
      },
      "GET /backend-api/conversation/conv-tool-only/stream_status": {status:200,body:{status:"COMPLETE"}},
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
    model:"gpt-6-2-thinking",reasoning_effort:"max",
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

  time += 6000;
  // 3. Async onError after in_progress MUST be surfaced by observeChat (not swallowed as settled!)
  const pending = await driver.sendMessage({ prompt: "Will fail async", wait_ms: 20 });
  assert.equal(pending.state, "in_progress");
  streamErrCb({ responseStatus: 429, message: "rate limited" });
  const obsErr = await driver.observeChat({});
  assert.equal(obsErr.state, "error");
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
  assert.equal(busy.state, "in_progress");
  assert.equal(busy.generating, true);
  assert.equal(busy.remote_stream_status, "IS_STREAMING");

  // Once server reports COMPLETE, observeChat returns settled with final assistant text
  remoteStatus = "COMPLETE";
  const settled = await driver.observeChat({ chat_id: "conv-mobile-1" });
  assert.equal(settled.state, "settled");
  assert.equal(settled.generating, false);
  assert.equal(settled.remote_stream_status, "COMPLETE");
  assert.equal(settled.ready_for_send, true);
  assert.equal(settled.assistant_text, "Done!");
});

test("known-chat readiness requires positive terminal stream and idle async activity", async () => {
  let time = 100_000;
  let remoteStatus = "COMPLETE";
  let asyncStatus;
  let historyReads = 0;
  const chat = "conv-readiness";
  const { driver } = createMockEnv({
    now: () => time,
    apiMap: {
      [`GET /backend-api/conversation/${chat}/stream_status`]: {
        status: 200, body: () => ({ status: remoteStatus }),
      },
      [`GET /backend-api/conversation/${chat}`]: {
        status: 200, body: () => {
          historyReads++;
          return { async_status: asyncStatus, current_node: "n1",
            mapping: { n1: { parent: null, message: {
              id: "m1", author: { role: "assistant" },
              content: { content_type: "text", parts: ["Previous answer"] },
            } } } };
        },
      },
    },
  });
  const observe = async () => {
    time += 60_000;
    return driver.observeChat({ chat_id: chat });
  };
  for (const status of ["UNAVAILABLE", "UNKNOWN_FUTURE", "", null, {}]) {
    remoteStatus = status;
    const result = await observe();
    assert.equal(result.state, "error", JSON.stringify(result));
    assert.notEqual(result.ready_for_send, true);
    assert.notEqual(result.terminal_turn, true);
  }
  assert.equal(historyReads, 0, "old history cannot prove an unknown stream idle");
  remoteStatus = "COMPLETE";
  for (const activity of [3, 5, 6]) {
    asyncStatus = activity;
    const result = await observe();
    assert.equal(result.state, "in_progress");
    assert.equal(result.generating, true);
    assert.notEqual(result.ready_for_send, true);
  }
  for (const activity of [1, 2, 7, 99, "3", {}]) {
    asyncStatus = activity;
    const result = await observe();
    assert.equal(result.state, "error");
    assert.equal(result.error, "conversation_activity_unconfirmed");
    assert.notEqual(result.ready_for_send, true);
    assert.notEqual(result.terminal_turn, true);
  }
  for (const activity of [undefined, null, 4]) {
    asyncStatus = activity;
    const result = await observe();
    assert.equal(result.state, "settled");
    assert.equal(result.ready_for_send, true);
    assert.equal(result.chat_id, chat);
    assert.equal(result.generating, false);
  }
  remoteStatus = "FAILURE";
  const failed = await observe();
  assert.equal(failed.state, "error");
  assert.equal(failed.error, "remote_stream_failed");
  assert.equal(failed.ready_for_send, true);
  assert.notEqual(failed.terminal_turn, true);
  assert.equal(failed.assistant_text, undefined);
  // A remote readiness read can never stand in for an explicit local lane.
  const missing = await driver.observeChat({ chat_id: chat, lane_id: "missing" });
  assert.equal(missing.state, "not_found");
  assert.notEqual(missing.ready_for_send, true);
});

test("COMPLETE requires confirmed conversation read and explicit lane identity", async () => {
  let time = 100_000;
  const valid = {
    current_node: "n2", mapping: {
      n1: { parent: null, message: { id: "m1", author: { role: "user" },
        content: { content_type: "text", parts: ["Check"] } } },
      n2: { parent: "n1", message: { id: "m2", author: { role: "assistant" },
        content: { content_type: "text", parts: ["Fresh attached answer"] } } },
    },
  };
  const read = { status: 503, body: { error: "unavailable" } };
  const chat = "conv-read-recovery";
  const { driver } = createMockEnv({
    now: () => time,
    apiMap: {
      [`GET /backend-api/conversation/${chat}/stream_status`]: {
        status: 200, body: { status: "COMPLETE" },
      },
      [`GET /backend-api/conversation/${chat}`]: read,
    },
  });
  for (const [status, body] of [[503, { error: "unavailable" }],
      [404, { error: "not_found" }], [200, "invalid json"], [200, {}],
      [200, { current_node: "n2", mapping: { n2: { ...valid.mapping.n2, parent: "missing" } } }],
      [200, { current_node: "n2", mapping: { n2: { ...valid.mapping.n2, parent: "n2" } } }]]) {
    time += 60_000;
    Object.assign(read, { status, body });
    const result = await driver.observeChat({ chat_id: chat });
    assert.equal(result.state, "error", JSON.stringify(result));
    assert.notEqual(result.terminal_turn, true);
  }
  time += 60_000;
  Object.assign(read, { status: 200, body: valid });
  const settled = await driver.observeChat({ chat_id: chat });
  assert.equal(settled.state, "settled");
  assert.equal(settled.assistant_text, "Fresh attached answer");
  assert.equal((await driver.observeChat({ chat_id: chat, lane_id: "missing" })).state, "not_found");
});

test("explicit local absence is identity-bound after restart and settled-lane eviction", async () => {
  let time = 100_000;
  const options = { now: () => time,
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } } };
  const original = createMockEnv(options);
  const first = await original.driver.sendMessage({ prompt: "original", lane_id: "evicted-lane", wait_ms: 1000 });
  assert.equal(first.state, "settled");
  const chat = first.chat_id;
  const lookup = { lane_id: "evicted-lane", ...(chat ? { chat_id: chat } : {}), local_only: true };
  const known = await original.driver.observeChat(lookup);
  assert.equal(known.state, "settled");
  assert.notEqual(known.local_identity_missing, true);
  const mismatch = await original.driver.observeChat({ ...lookup, chat_id: "wrong-chat" });
  assert.equal(mismatch.state, "not_found");
  assert.notEqual(mismatch.local_identity_missing, true);
  const restarted = createMockEnv(options);
  const absence = { state: "not_found", generating: false, local_identity_missing: true,
    lane_id: "evicted-lane", chat_id: chat || null };
  assert.deepEqual({ ...await restarted.driver.observeChat(lookup) }, absence);
  assert.deepEqual({ ...await restarted.driver.observeChat({ lane_id: "evicted-lane", local_only: true }) },
    { ...absence, chat_id: null });
  assert.equal(restarted.startCalls.length, 0);
  for (let i = 0; i < 33; i++) {
    time += 61_000;
    const sent = await original.driver.sendMessage({ prompt: `other ${i}`, lane_id: `other-${i}`, wait_ms: 1000 });
    assert.equal(sent.state, "settled", JSON.stringify(sent));
  }
  assert.deepEqual({ ...await original.driver.observeChat(lookup) }, absence);
  assert.equal(original.startCalls.length, 34);
});

test("pinned send verifies the live account and the continued chat's project before dispatch", async () => {
  let account = "acct-original";
  const { driver, startCalls } = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: () => ({ account_id: account }) },
      "GET /backend-api/conversation/conv-other-project": {
        status: 200, body: snapshot("node","g-p-other"),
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

test("pinned chat and project reads require exact current native account and user",async()=>{
  let account="acct-fixture",user="user-fixture",changed=false,reads=0,time=100000;
  const pins={expected_account_id:"acct-fixture",expected_user_id:"user-fixture"};
  const env=createMockEnv({now:()=>time,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({id:user,account_id:account})},
    "GET /backend-api/conversation/chat-fixture":{status:200,body:opts=>{
      reads++;assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct-fixture");
      if(changed)user="other-user";
      return snapshot("node","g-p-fixture");
    }},
    "GET /backend-api/gizmos/g-p-fixture":{status:200,body:opts=>{
      reads++;assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct-fixture");
      return {gizmo:{id:"g-p-fixture",display:{name:"Fixture"}}};
    }}
  }});
  const read=async(extra={})=>{
    time+=61000;
    return env.driver.readChat({chat_id:"chat-fixture",...pins,...extra});
  };
  let c=await read();
  assert.equal(c.identity_verified,true,JSON.stringify(c));
  assert.equal(c.account_id,"acct-fixture");assert.equal(c.user_id,"user-fixture");
  assert.equal(c.gizmo_id,"g-p-fixture");
  time+=61000;
  const p=await env.driver.readProject({project_id:"g-p-fixture",metadata_only:true,...pins});
  assert.equal(p.identity_verified,true,JSON.stringify(p));
  assert.equal(p.project_id,"g-p-fixture");assert.equal(p.name,"Fixture");
  assert.equal(reads,2);
  assert.equal((await read({expected_user_id:null})).error,"pinned_read_identity_unconfirmed");
  account="other-account";
  assert.equal((await read()).error,"pinned_read_identity_unconfirmed");
  account="acct-fixture";user="other-user";
  assert.equal((await read()).error,"pinned_read_identity_unconfirmed");
  assert.equal(reads,2);
  user="user-fixture";changed=true;
  c=await read();
  assert.equal(c.error,"pinned_read_identity_unconfirmed");
  assert.equal(c.messages,undefined);
  assert.equal(reads,3);
  assert.equal(env.startCalls.length,0);
});

test("title admission distinguishes transient identity reads and contradictory conversation identity",async()=>{
  let time=100000,meStatus=503,other=false,writes=0;
  const pins={expected_account_id:"acct-title",expected_user_id:"user-title",strict_project:true,expected_project_id:"g-p-title"};
  const env=createMockEnv({now:()=>time,apiMap:{
    "GET /backend-api/me":{status:()=>meStatus,body:()=>({id:"user-title",account_id:"acct-title"})},
    "GET /backend-api/conversation/chat-title":{status:200,body:()=>({...snapshot("node","g-p-title"),conversation_id:other?"other-chat":"chat-title",title:"Original"})},
    "PATCH /backend-api/conversation/chat-title":{status:200,body:()=>{writes++;return {success:true};}}
  }});
  let result=await env.driver.renameChat({chat_id:"chat-title",title:"New",title_attempt_id:"b".repeat(64),title_nonce:"1".repeat(32),...pins});
  assert.equal(result.error,"backend_http_503");assert.equal(writes,0);
  time+=61000;meStatus=200;other=true;
  result=await env.driver.readChat({chat_id:"chat-title",...pins});
  assert.equal(result.state,"error");assert.equal(result.identity_verified,undefined);assert.equal(writes,0);
});

test("title reconciliation verifies scope and terminal readback without replaying an uncertain write",async()=>{
  let account="acct-title",user="user-title",project="g-p-title",title="Auto title";
  let writes=0,reads=0,time=100000,mode="success",readMode=null,seq=0,release,entered;
  const pins={expected_account_id:account,expected_user_id:user,strict_project:true,expected_project_id:project};
  const env=createMockEnv({now:()=>time,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({id:user,account_id:account})},
    "GET /backend-api/conversation/chat-title":{status:200,body:opts=>{
      assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct-title");reads++;
      if(readMode==="account-change")user="other-user";
      if(readMode==="missing-title")return {gizmo_id:project};
      return {conversation_id:"chat-title",gizmo_id:project,title};
    }},
    "PATCH /backend-api/conversation/chat-title":{status:200,body:async opts=>{
      assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct-title");writes++;
      if(mode==="delayed") {entered();await new Promise(r=>release=r);}
      title=JSON.parse(opts.body).title;
      if(mode==="lost")throw Error("connection lost after mutation");
      if(mode==="overwritten")title="Generated late title";
      return {success:true};
    }}
  }});
  const request=(extra={})=>({chat_id:"chat-title",title:"Canonical title",...pins,title_attempt_id:(++seq).toString(16).padStart(64,"0"),title_nonce:"1".repeat(32),...extra});
  const rename=async(extra={})=>{time+=61000;return env.driver.renameChat(request(extra));};
  mode="delayed";const first=request();const started=new Promise(r=>entered=r);
  const active=env.driver.renameChat(first);await started;
  assert.equal((await env.driver.renameChat({...first,observe_only:true})).state,"pending");
  assert.equal((await env.driver.renameChat(first)).state,"pending");assert.equal(writes,1);
  release();const completed=await active;assert.equal(completed.title_effect_settled,true);assert.equal(completed.title_verified,true);
  assert.equal((await env.driver.renameChat({...first,observe_only:true})).title_verified,true);assert.equal(writes,1);
  mode="success";let result=await rename();assert.equal(result.title_verified,true);assert.equal(result.changed,false);assert.equal(writes,1);
  title="Generated late title";mode="overwritten";result=await rename();assert.equal(result.error,"rename_title_unconfirmed");assert.equal(result.title_effect_settled,true);assert.equal(writes,2);
  mode="success";result=await rename();assert.equal(result.title_verified,true);assert.equal(result.changed,true);assert.equal(writes,3);
  title="Different title";project="other-project";assert.equal((await rename()).error,"rename_project_mismatch");assert.equal(writes,3);
  project="g-p-title";account="other-account";const before=reads;assert.equal((await rename()).error,"rename_identity_unconfirmed");assert.equal(reads,before);assert.equal(writes,3);
  account="acct-title";readMode="account-change";assert.equal((await rename()).error,"rename_identity_unconfirmed");assert.equal(writes,3);
  user="user-title";readMode="missing-title";assert.equal((await rename()).error,"rename_title_unconfirmed");assert.equal(writes,3);
  readMode=null;project=null;assert.equal((await rename({expected_project_id:null})).title_verified,true);assert.equal(writes,4);
  mode="lost";title="Different";time+=61000;const unknown=request({expected_project_id:null});
  result=await env.driver.renameChat(unknown);assert.equal(result.state,"pending");assert.equal(result.title_effect_settled,undefined);assert.equal(writes,5);
  assert.equal((await env.driver.renameChat({...unknown,observe_only:true})).state,"pending");assert.equal(writes,5);
  assert.equal(env.startCalls.length,0);
});

test("pinned user rejects another member of the same native account before effect", async()=>{
  let time=Date.now(),user="different-user";
  const env=createMockEnv({now:()=>time,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({account_id:"same-account",id:user})},
    ["GET /backend-api"+modelQuery()]:{status:200,body:fixtureCatalog()},
  }});
  const send=(lane)=>env.driver.sendMessage({lane_id:lane,prompt:"fixture",wait_ms:50,
    strict_project:true,expected_account_id:"same-account",expected_user_id:"original-user",project_id:null,
    model:"gpt-6-2-thinking",reasoning_effort:"max"});
  const wrong=await send("wrong-user");
  assert.equal(wrong.error,"pinned_user_mismatch",JSON.stringify(wrong));
  assert.equal(wrong.pre_dispatch,true);
  assert.equal(env.startCalls.length,0);
  user="original-user";time+=61_000;
  const correct=await send("correct-user");
  assert.equal(correct.state,"settled",JSON.stringify(correct));
  assert.equal(correct.selection.user_id,"original-user");
  assert.equal(env.startCalls.length,1);
  user="different-user";time+=61_000;
  const changed=await send("changed-user");
  assert.equal(changed.error,"pinned_user_mismatch",JSON.stringify(changed));
  assert.equal(env.startCalls.length,1);
});

test("all native sends resolve authoritative choices, not suffixes or unverified picker claims", async () => {
  let time = Date.now();
  let account = "acct-original";
  let raw = fixtureCatalog();
  const { driver, startCalls } = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": { status: 200, body: () => ({ account_id: account }) },
      ["GET /backend-api" + modelQuery()]: { status: 200, body: () => raw },
      ["GET /backend-api" + modelQuery(true)]: { status: 200, body: () => raw },
      "GET /backend-api/conversation/conv-managed/stream_status": {status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/conv-managed": { status: 200, body: snapshot("node","g-p-managed") },
      "GET /backend-api/conversation/conv-unscoped": { status: 200, body: snapshot("node") },
    },
  });
  let lane = 0;
  const send = (selection, managed = false) => {
    time += 61_000;
    return driver.sendMessage({ expected_account_id:"acct-original", lane_id:`selection-${++lane}`,
      prompt:"Selection",wait_ms:50,strict_project:managed,orch_wake:managed,...selection });
  };
  for (const [selection, model, effort, managed] of [
    [{}, "gpt-6-2-thinking","max",false],
    [{model:"chatgpt-follow-latest",reasoning_effort:"none"}, "gpt-6-2-thinking","max",false],
    [{model:"gpt-6-2-thinking",reasoning_effort:"max"},"gpt-6-2-thinking","max",true],
    [{model:"gpt-6-2-instant",reasoning_effort:"none"},"gpt-6-2-instant",null,false],
    [{model:"auto"},"auto",null,true],
  ]) {
    const receipt=await send(selection,managed);
    assert.equal(receipt.state,"settled",JSON.stringify(receipt));
    assert.equal(receipt.selection.scope,"wire_only");
    assert.equal(receipt.selection.model,model);
    assert.equal(receipt.selection.thinking_effort,effort);
    assert.equal(receipt.selection.account_id,"acct-original");
    assert.equal(receipt.selection.picker_verified,false);
    const {request,expectedAccountId}=startCalls.at(-1);
    assert.equal(expectedAccountId,"acct-original");
    assert.equal(request.model,model);
    assert.equal(request.thinking_effort??null,effort);
  }
  const continued=await send({model:"gpt-6-2-thinking",reasoning_effort:"max",
    project_id:"g-p-managed",chat_id:"conv-managed"},true);
  assert.equal(continued.state,"settled",JSON.stringify(continued));
  assert.equal(startCalls.at(-1).request.conversation_id,"conv-managed");
  assert.equal(continued.selection.catalog_scope,"gizmo");
  const count=startCalls.length;
  for (const [selection,error] of [
    [{chat_id:"conv-managed",project_id:"g-p-managed"},"model_selection_unconfirmed"],
    [{model:"chatgpt-follow-latest",reasoning_effort:"max"},"model_selection_unconfirmed"],
    [{model:"gpt-6-2-thinking",reasoning_effort:"bogus"},"model_selection_unconfirmed"],
    [{model:"gpt-6-2-instant",reasoning_effort:"max"},"model_selection_unconfirmed"],
    [{model:"auto",reasoning_effort:"max"},"model_selection_unconfirmed"],
    [{model:"unknown-thinking",reasoning_effort:"max"},"model_selection_unconfirmed"],
    [{model:"gpt-hidden-thinking",reasoning_effort:"max"},"model_selection_unconfirmed"],
    [{model:"gpt-6-2-thinking",reasoning_effort:"max",chat_id:"conv-managed"},"pinned_project_mismatch"],
    [{model:"auto",project_id:"g-p-managed",chat_id:"conv-unscoped"},"pinned_project_mismatch"],
  ]) {
    const receipt=await send(selection,true);
    assert.equal(receipt.error,error,JSON.stringify(receipt));
    assert.equal(receipt.pre_dispatch,true);
    assert.equal(startCalls.length,count);
  }
  raw=null;
  assert.equal((await send({model:"gpt-6-2-thinking",reasoning_effort:"max"})).error,"model_authority_unconfirmed");
  account="acct-changed";
  assert.equal((await send({model:"auto"})).error,"pinned_account_mismatch");
  assert.equal(startCalls.length,count);
});

test("native admission rechecks the exact reserved chat after selection and before effect", async () => {
  const chat = "conv-fence";
  let time = 100_000;
  let reads = 0;
  let streamState = "COMPLETE";
  let lateHead = "head-a";
  let lateAsync = null;
  let lateProject = "project-a";
  const {driver,startCalls} = createMockEnv({
    now: () => time,
    apiMap: {
      "GET /backend-api/me": {status:200,body:{id:"u",account_id:"acct"}},
      [`GET /backend-api/conversation/${chat}`]: {status:200,body:opts => {
        assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct");
        const first = reads++ === 0;
        return {...snapshot(first ? "head-a" : lateHead, first ? "project-a" : lateProject),
          async_status:first ? null : lateAsync};
      }},
      [`GET /backend-api/conversation/${chat}/stream_status`]: {status:200,body:opts => {
        assert.equal(opts.headers["X-OpenAI-Expected-Account-Id"],"acct");
        return {status:streamState};
      }},
    },
  });
  const send = async (label) => {
    time += 61_000;
    reads = 0;
    return driver.sendMessage({lane_id:label,chat_id:chat,project_id:"project-a",
      expected_account_id:"acct",model:"gpt-6-2-thinking",reasoning_effort:"max",
      prompt:"fixture",wait_ms:1000});
  };
  streamState = "IS_STREAMING";
  let result = await send("busy");
  assert.equal(result.error,"conversation_busy",JSON.stringify(result));
  assert.equal(result.pre_dispatch,true);
  streamState = "UNRECOGNIZED";
  assert.equal((await send("unknown")).error,"stream_status_unconfirmed");
  streamState = "COMPLETE";
  lateAsync = 5;
  assert.equal((await send("async")).error,"conversation_busy");
  lateAsync = 99;
  assert.equal((await send("unknown-async")).error,"conversation_activity_unconfirmed");
  lateAsync = null;
  lateHead = "head-b";
  assert.equal((await send("head-changed")).error,"conversation_changed");
  lateHead = "head-a";
  lateProject = "project-b";
  assert.equal((await send("project-changed")).error,"conversation_changed");
  assert.equal(startCalls.length,0);
  assert.equal((await driver.observeChat({lane_id:"head-changed",local_only:true})).selection,undefined);
  lateProject = "project-a";
  streamState = "FAILURE"; // confirmed prior failure is idle, not a successful prior turn
  result = await send("ready");
  assert.equal(result.state,"settled",JSON.stringify(result));
  assert.equal(startCalls.length,1);
  const observed = await driver.observeChat({lane_id:"ready",chat_id:chat,local_only:true});
  assert.equal(observed.selection.model,"gpt-6-2-thinking");
  assert.equal(observed.selection.thinking_effort,"max");
});

test("future catalog choices use authoritative version and effort order, not names or fabricated fallback", async () => {
  let time=100_000;
  const raw=fixtureCatalog();
  raw.models.push({slug:"future-r",title:"Future",reasoning_type:"reasoning",
    thinking_efforts:effortList("max","new-power","min"),default_thinking_effort:"min"});
  raw.versions.unshift({id:"disabled-copy",disabled:true,slugs:["future-r"],
    intelligence_presets:[choice("future-r","thinking","new-power")]});
  raw.versions.find(v=>v.id==="latest").slugs.unshift("future-r");
  raw.versions.find(v=>v.id==="latest").intelligence_presets.unshift(choice("future-r","thinking","max"));
  raw.slider_settings=[{model_slug:"future-r",thinking_effort:"min"},{model_slug:"future-r",thinking_effort:"max"},{model_slug:"future-r",thinking_effort:"new-power"}];
  const {driver,startCalls}=createMockEnv({now:()=>time,catalog:raw,
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct"}}}});
  const send=async (opts={})=>{
    time+=61_000;
    return driver.sendMessage({prompt:"fixture",wait_ms:1000,...opts});
  };
  let result=await send();
  assert.equal(result.selection.model,"future-r",JSON.stringify(result));
  assert.equal(result.selection.thinking_effort,"new-power");
  result=await send({model:"future-r",reasoning_effort:"min"});
  assert.equal(result.selection.thinking_effort,"min");
  const count=startCalls.length;
  raw.slider_settings=[];
  result=await send();
  assert.equal(result.error,"model_selection_unconfirmed",JSON.stringify(result));
  assert.equal(startCalls.length,count,"unknown latest order must not silently fall back to older model");
  // An explicit supported pair remains meaningful when total order is unknown.
  result=await send({model:"future-r",reasoning_effort:"new-power"});
  assert.equal(result.selection.thinking_effort,"new-power");
  raw.models.find(m=>m.slug==="future-r").thinking_efforts.push({});
  result=await send();
  assert.equal(result.error,"model_authority_unconfirmed");
  assert.equal(startCalls.length,count+1);
});

test("continuation assertions cannot change or invent the existing owner selection", async () => {
  let time=100_000;
  let head="head-first";
  let sent=0;
  const {driver,startCalls}=createMockEnv({now:()=>time,
    apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"acct"}},
      "GET /backend-api/conversation/conv-preserve":{status:200,body:()=>snapshot(head)},
      "GET /backend-api/conversation/conv-preserve/stream_status":{status:200,body:{status:"COMPLETE"}},
    },
    completionBehavior(args) {
      const id=++sent===1 ? "head-first" : "head-next";
      queueMicrotask(()=>{
        args.onDecodedEvent({update:{type:"message",conversationId:"conv-preserve",
          message:{id,author:{role:"assistant"},recipient:"all",channel:"final",
            status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["fixture"]}}}});
        args.onComplete({reason:"done"});
      });
      return {streamRequestId:"stream-preserve-"+sent};
    }
  });
  const first=await driver.sendMessage({prompt:"new",wait_ms:1000,
    model:"gpt-6-2-thinking",reasoning_effort:"max",lane_id:"initial"});
  assert.equal(first.state,"settled",JSON.stringify(first));
  const send=async (model,effort)=>{
    time+=61_000;
    return driver.sendMessage({prompt:"continue",wait_ms:1000,chat_id:"conv-preserve",
      model,reasoning_effort:effort,preserve_selection:true,expected_account_id:"acct",
      bound_selections:[first.native_settlement]});
  };
  const change=await send("gpt-6-2-thinking","high");
  assert.equal(change.error,"model_selection_unconfirmed",JSON.stringify(change));
  assert.equal(change.pre_dispatch,true);
  head="external-head";
  const stale=await send("gpt-6-2-thinking","max");
  assert.equal(stale.error,"model_selection_unconfirmed",JSON.stringify(stale));
  assert.equal(startCalls.length,1);
  head="head-first";
  const preserved=await send("gpt-6-2-thinking","max");
  assert.equal(preserved.state,"settled",JSON.stringify(preserved));
  assert.equal(preserved.selection.thinking_effort,"max");
  assert.equal(startCalls.length,2);
});

test("bounded control completion emits the original settlement independently of stream subscription", async()=>{
  let args;
  const env=createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct"}}},
    completionBehavior(a){args=a;return {streamRequestId:"control-request"};}
  });
  const pending=await env.driver.sendMessage({prompt:"control",lane_id:"control-lane",
    owner_receipt_nonce:"nonce-1",model:"gpt-6-2-thinking",reasoning_effort:"max",wait_ms:0});
  assert.equal(pending.state,"in_progress");
  assert.equal(env.streamUpdates.length,1);
  const preparation=env.streamUpdates[0];
  assert.equal(preparation.kind,"native_prepared");
  assert.equal(preparation.prepared.parent_id,args.request.parent_message_id);
  assert.equal(preparation.prepared.inputs[0].id,args.request.messages[0].id);
  assert.equal(preparation.prepared.selection.thinking_effort,"max");
  args.onDecodedEvent({update:{type:"message",conversationId:"control-chat",
    message:{id:"control-head",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["done"]}}}});
  args.onComplete({reason:"done"});
  args.onComplete({reason:"done"});
  const events=env.streamUpdates.filter(e=>e.kind==="native_finished");
  assert.equal(events.length,1);
  const event=events[0];
  assert.equal(event.lane_id,"control-lane");
  assert.equal(event.nonce,"nonce-1");
  assert.equal(event.receipt.chat_id,"control-chat");
  assert.equal(event.receipt.remote_head,"control-head");
  assert.equal(event.receipt.selection.thinking_effort,"max");
  const observed=await env.driver.observeChat({lane_id:"control-lane",chat_id:"control-chat"});
  assert.deepEqual(JSON.parse(JSON.stringify(observed.native_settlement)),event.receipt);
  const replay=await env.driver.sendMessage({prompt:"control",lane_id:"control-lane",wait_ms:0});
  assert.equal(replay.pre_dispatch,false);
  assert.equal(env.startCalls.length,1);
});

test("native request cannot dispatch before exact durable preparation acknowledgement",async()=>{
  let event,ack,notify;
  const prepared=new Promise(resolve=>{notify=resolve;});
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct"}}},
    preparationAck(e,a){event=e;ack=a;notify();}});
  const pending=env.driver.sendMessage({prompt:"prepared",lane_id:"lane",owner_receipt_nonce:"nonce",wait_ms:1000});
  await prepared;
  assert.equal(env.startCalls.length,0);
  assert.equal(env.driver.ackNativePreparation({lane_id:event.lane_id,nonce:"wrong",ok:true}),false);
  assert.equal(env.startCalls.length,0);
  ack(false);
  const rejected=await pending;
  assert.equal(rejected.error,"native_preparation_unconfirmed");
  assert.equal(rejected.pre_dispatch,true);
  assert.equal(env.startCalls.length,0);
  const finished=env.streamUpdates.filter(e=>e.kind==="native_finished");
  assert.equal(finished.length,1);
  assert.equal(finished[0].dispatched,false);
  assert.equal(finished[0].receipt,null);
  assert.equal(finished[0].rejection.error,rejected.error);
  assert.equal(finished[0].rejection.pre_dispatch,true);
  assert.equal(finished[0].rejection.lane_id,"lane");
  assert.equal(env.driver.ackNativePreparation({lane_id:event.lane_id,nonce:event.nonce,ok:true}),false);
});
test("aborted, unknown and missing native completion reasons never establish settlement",async()=>{
  for (const reason of ["aborted","eof","future-reason",undefined]) {
    let args;
    const env=createMockEnv({
      apiMap:{"GET /backend-api/me":{status:200,body:{id:"fixture-user",account_id:"fixture-acct"}}},
      completionBehavior(a){args=a;return {streamRequestId:"request"};}
    });
    const pending=await env.driver.sendMessage({prompt:"original",lane_id:"original-lane",
      owner_receipt_nonce:"fixture-nonce",wait_ms:0});
    assert.equal(pending.state,"in_progress");
    assert.equal(args.expectedAccountId,"fixture-acct");
    assert.deepEqual(JSON.parse(JSON.stringify(args.expectedIdentity)),{accountId:"fixture-acct",userId:"fixture-user"});
    args.assertRequestCurrent();
    args.onDecodedEvent({update:{type:"message",conversationId:"fixture-chat",
      message:{id:"fixture-head",author:{role:"assistant"},recipient:"all",channel:"final",
        status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["partial"]}}}});
    args.onComplete(reason===undefined ? {} : {reason});
    args.onComplete({reason:"done"}); // a late callback cannot reverse the outcome
    assert.throws(()=>args.assertRequestCurrent());
    const finished=env.streamUpdates.filter(e=>e.kind==="native_finished");
    assert.equal(finished.length,1);
    assert.equal(finished[0].dispatched,true);
    assert.equal(finished[0].completed,false);
    assert.equal(finished[0].receipt,null);
    const observed=await env.driver.observeChat({lane_id:"original-lane",chat_id:"fixture-chat"});
    assert.equal(observed.state,"error",JSON.stringify(observed));
    assert.equal(observed.error,"native_completion_unconfirmed");
    assert.equal(observed.native_settlement,undefined);
    assert.equal(env.startCalls.length,1);
  }
});

test("lost native completion reconciles only its prepared input branch and terminal evidence",async()=>{
  let status="COMPLETE",account="acct",user="user-fixture",project="g-p-fixture";
  let time=100_000,reads=0;
  let head="answer",parent="parent",inputId="original-user",endTurn=true,extra=false,partial=false;
  const selection={scope:"wire_only",picker_verified:false,model:"future-reasoner",
    thinking_effort:"future-power",account_id:"acct",project_id:"g-p-fixture",catalog_scope:"gizmo"};
  selection.user_id="user-fixture";
  const prepared={parent_id:"parent",
    inputs:[{id:"original-user",role:"user"},{id:"original-dev",role:"developer"}],selection};
  const pending={lane_id:"original-lane",nonce:"original-nonce",chat_id:"original-chat",
    prepared,stop_confirmed:false,temporary:false};
  function conversation(){
    const mapping={
      parent:{parent:null,message:null},
      other:{parent:null,message:null},
      input:{parent,message:{id:inputId,author:{role:"user"},content:{parts:["same text is not proof"]}}},
      developer:{parent:"input",message:{id:"original-dev",author:{role:"developer"},content:{parts:["fixture"]}}},
      answer:{parent:extra?"foreign":"developer",message:{id:"answer",author:{role:"assistant"},
        recipient:"all",channel:"final",status:partial?"in_progress":"finished_successfully",
        end_turn:endTurn,content:{content_type:"text",parts:["exact result"]}}},
      foreign:{parent:"developer",message:{id:"foreign-user",author:{role:"user"},content:{parts:["another turn"]}}},
    };
    return {current_node:head,gizmo_id:project,mapping};
  }
  const env=createMockEnv({now:()=>time,afterBackendCall:()=>reads++,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({id:user,account_id:account})},
    "GET /backend-api/conversation/original-chat":{status:200,body:()=>conversation()},
    "GET /backend-api/conversation/original-chat/stream_status":{status:200,body:()=>({status})},
  }});
  const observe=async(overrides={})=>{
    time+=61_000;
    return env.driver.observeChat({lane_id:"original-lane",pending_native:pending,...overrides});
  };
  const local=await observe({local_only:true});
  assert.equal(local.state,"error");
  assert.equal(local.remote_recovery_required,true);
  assert.notEqual(local.local_identity_missing,true);
  assert.equal(reads,0,"local pending proof must not read the backend");
  const success=await observe();
  assert.ok(reads>0);
  assert.equal(success.state,"settled",JSON.stringify(success));
  assert.equal(success.native_recovered,true);
  assert.equal(success.native_settlement.selection.model,"future-reasoner");
  assert.equal(success.native_settlement.selection.thinking_effort,"future-power");
  assert.equal(success.native_settlement.remote_head,"answer");
  assert.equal(success.assistant_text,"exact result");
  for (const mutate of [
    ()=>{inputId="other-user";},()=>{inputId="original-user";parent="other";},
    ()=>{parent="parent";extra=true;},()=>{extra=false;project="other-project";},
    ()=>{project="g-p-fixture";account="other";},()=>{account="acct";user="other-user";},
    ()=>{user="user-fixture";status="IS_STREAMING";},
  ]) {
    mutate();const r=await observe();
    assert.equal(r.state,"error",JSON.stringify(r));
    assert.equal(r.native_settlement,undefined);
    assert.notEqual(r.local_identity_missing,true);
  }
  status="FAILURE";head="developer";
  const failed=await observe();
  assert.equal(failed.state,"error",JSON.stringify(failed));
  assert.equal(failed.error,"remote_stream_failed");
  assert.equal(failed.terminal_turn,true);
  assert.equal(failed.native_settlement.selection_settled,false);
  assert.equal(failed.native_settlement.message_id,null);
  status="COMPLETE";head="answer";endTurn=false;partial=true;
  assert.equal((await observe()).error,"native_reconciliation_required");
  pending.stop_confirmed=true;
  const stopped=await observe();
  assert.equal(stopped.state,"stopped",JSON.stringify(stopped));
  assert.equal(stopped.native_settlement.selection_settled,false);
  pending.chat_id=null;
  assert.equal((await observe()).error,"native_reconciliation_required","no scan for an unknown new chat");
  const explicit=await observe({chat_id:"original-chat"});
  assert.equal(explicit.state,"stopped");
  assert.equal(env.startCalls.length,0);
});

test("historical lane proof is local; explicit recovery reads only the original public result",async()=>{
  let head="saved-head",account="acct",project="g-p-fixture",status="COMPLETE";
  let time=100_000,reads=0,streamReads=0,originalPresent=true,hidden=false,messageId="saved-head";
  const receipt={state:"settled",generating:false,selection_settled:true,lane_id:"saved-lane",
    chat_id:"saved-chat",remote_head:"saved-head",message_id:"saved-head",
    selection:{scope:"wire_only",picker_verified:false,model:"gpt-6-2-thinking",
      thinking_effort:"max",account_id:"acct",project_id:"g-p-fixture",catalog_scope:"gizmo"}};
  const conversation=()=>{
    const saved={parent:null,message:{id:messageId,author:{role:"assistant"},channel:"final",
      status:"finished_successfully",end_turn:true,
      metadata:{is_visually_hidden_from_conversation:hidden},content:{content_type:"text",parts:["Original exact result"]}}};
    const mapping=originalPresent?{"saved-head":saved}:{};
    if(head!=="saved-head") mapping[head]={parent:originalPresent?"saved-head":null,message:{id:head,
      author:{role:"assistant"},channel:"final",status:"finished_successfully",end_turn:true,
      content:{content_type:"text",parts:["Unrelated newer result"]}}};
    return {current_node:head,gizmo_id:project,mapping};
  };
  const env=createMockEnv({now:()=>time,afterBackendCall:()=>reads++,apiMap:{
    "GET /backend-api/me":{status:200,body:()=>({account_id:account})},
    "GET /backend-api/conversation/saved-chat":{status:200,body:()=>conversation()},
    "GET /backend-api/conversation/saved-chat/stream_status":{status:200,body:()=>{streamReads++;return {status};}}
  }});
  const observe=async(extra={})=>{
    time+=61_000;
    return env.driver.observeChat({lane_id:"saved-lane",durable_lane:receipt,...extra});
  };
  const pending=await env.driver.observeChat({lane_id:"uncertain-lane",pending_native:true,local_only:true});
  assert.equal(pending.error,"native_reconciliation_required");
  assert.notEqual(pending.local_identity_missing,true);
  const local=await observe({local_only:true});
  assert.equal(local.state,"settled");
  assert.equal(local.historical_disposition,true);
  assert.equal(local.output_unavailable,true);
  assert.equal(local.assistant_text,undefined);
  assert.equal(reads,0);
  assert.equal((await observe({chat_id:"wrong-chat",local_only:true})).error,"durable_lane_identity_unconfirmed");
  assert.equal(reads,0);
  const first=await observe();
  assert.equal(first.state,"settled",JSON.stringify(first));
  assert.equal(first.chat_id,"saved-chat");
  assert.equal(first.selection.thinking_effort,"max");
  assert.equal(first.output_unavailable,false);
  assert.equal(first.assistant_text,"Original exact result");
  head="advanced-head";status="IS_STREAMING";
  const advanced=await observe();
  assert.equal(advanced.state,"settled");
  assert.equal(advanced.assistant_text,"Original exact result");
  assert.equal(streamReads,0,"historical proof and original output are not current readiness");
  for(const mutate of [
    ()=>{originalPresent=false;},()=>{originalPresent=true;messageId="other-message";},
    ()=>{messageId="saved-head";hidden=true;},()=>{hidden=false;project=null;},
    ()=>{project="g-p-fixture";account="other-account";}
  ]){
    mutate();const before=reads;
    const l=await observe({local_only:true});
    assert.equal(l.state,"settled");assert.equal(l.output_unavailable,true);assert.equal(reads,before);
    const r=await observe();
    assert.equal(r.state,"settled",JSON.stringify(r));
    assert.equal(r.output_unavailable,true);
    assert.equal(r.assistant_text,undefined);
    assert.ok(r.output_error);
  }
  account="acct";head="saved-head";status="COMPLETE";
  time+=61_000;
  const next=await env.driver.sendMessage({prompt:"continue",chat_id:"saved-chat",
    expected_account_id:"acct",project_id:"g-p-fixture",strict_project:true,
    preserve_selection:true,lane_id:"new-lane",bound_selections:[receipt],wait_ms:1000});
  assert.equal(next.state,"settled",JSON.stringify(next));
  assert.equal(next.selection.model,"gpt-6-2-thinking");
  assert.equal(next.selection.thinking_effort,"max");
  assert.equal(env.startCalls.length,1);
  assert.ok(streamReads>0,"new effect still requires current readiness");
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

test("streaming projects only public summaries, titles, recaps, commentary and answers", async () => {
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
    id, author: { role: "assistant" }, content, metadata, ...extra,
  });
  const decoded = (msg, isInputMessage = false) =>
    callbacks.onDecodedEvent({
      isInputMessage,
      update: { type: "message", conversationId: "conv-test", message: msg },
    });
  const thought = (summary, finished = false) => ({
    summary, content: "PRIVATE_THOUGHT_BODY", finished,
  });

  // 1. Input, raw thoughts, hidden groups, hidden recaps, and analysis are not public outputs.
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

  // 2. Content-only deltas preserve visibility in the complete snapshots.
  decoded(message("hidden-revision", {content_type:"thoughts", thoughts:[thought("HIDDEN_REVISION", true)]},
    {is_visually_hidden_from_conversation:true}));
  decoded(message("hidden-revision", {content_type:"thoughts", thoughts:[thought("HIDDEN_REVISION", true)]},
    {is_visually_hidden_from_conversation:true}));
  decoded(message("late-hidden", {content_type:"text",parts:["UNKNOWN_MUTABLE"]}, undefined,
    {status:"in_progress"}));
  decoded(message("late-hidden", {content_type:"text",parts:["HIDDEN_MUTABLE"]},
    {is_visually_hidden_from_conversation:true},{status:"finished_successfully"}));
  decoded(message("late-hidden", {content_type:"text",parts:["HIDDEN_MUTABLE"]},
    {is_visually_hidden_from_conversation:true},
    {channel:"final",status:"finished_successfully"}));
  decoded({...message("user-role", {content_type:"text",parts:["USER_ECHO"]}),author:{role:"user"}});
  decoded({...message("tool-role", {content_type:"text",parts:["TOOL_ECHO"]}),author:{role:"tool"}});
  // Public typed summary fields retain their normal mutable/committed lifecycle.
  decoded(message("think", {
    content_type: "thoughts",
    thoughts: [thought("Step 1 heading"), thought("Checking")],
  }, { is_user_visible: true }));
  callbacks.onUpdate({
    type: "message",
    conversationId: "conv-test",
    message: message("think", { content_type: "thoughts", thoughts: [thought("DUPLICATE_ON_UPDATE", true)] }),
  });
  decoded(message("think", {
    content_type: "thoughts",
    thoughts: [thought("Step 1 heading"), thought("Checking files", true)],
  }));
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
  assert.deepEqual(itemEvents, [
    ["lane", "thought:think:1", "reasoning_summary", "Step 1 heading", true],
    ["lane", "thought:think:2", "reasoning_summary", "Checking files", true],
    ["lane", "thought:think:3", "reasoning_summary", "Reviewing changes", true],
    ["lane", "title:titled:0", "reasoning_summary", "Reading metadata title", true],
    ["lane", "recap:recap", "reasoning_summary", "Visible recap", true],
    ["lane", "commentary:pre-1", "commentary", "Step 1 preamble", true],
  ]);

  callbacks.onComplete({reason:"done"});
  const settled = await result;
  assert.equal(settled.state, "settled");
  assert.equal(settled.account_id, "acc-1");
  assert.ok(!JSON.stringify(settled).includes("ECHO"));
  assert.ok(!JSON.stringify(settled).includes("DUPLICATE_ON_UPDATE"));
  for (const marker of ["PRIVATE_THOUGHT_BODY", "Direct thought line", "RAW_COT_HEADING", "HIDDEN_HEADING",
      "Thought for 3 seconds", "Full analysis reasoning", "HIDDEN_REVISION", "UNKNOWN_MUTABLE", "HIDDEN_MUTABLE", "USER_ECHO", "TOOL_ECHO"]) {
    assert.ok(!JSON.stringify(streamUpdates).includes(marker), marker);
    assert.ok(!JSON.stringify(settled).includes(marker), marker);
  }
  assert.equal(settled.assistant_text, "  Final 한국어 🚀 answer\nLine 2");
  assert.deepEqual(
    JSON.parse(JSON.stringify(settled.items)).map((x) => [x.kind, x.text]),
    [
      ["reasoning_summary", "Step 1 heading"],
      ["reasoning_summary", "Checking files"],
      ["reasoning_summary", "Reviewing changes"],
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
  nonStreamCallbacks.onComplete({reason:"done"});
  const nsSettled = await nsPromise;
  assert.deepEqual(JSON.parse(JSON.stringify(nsSettled.items)), [
    { id: "thought:t1:1", kind: "reasoning_summary", text: "Thinking step" },
    { id: "mcp:mcp1", kind: "reasoning_summary", text: "Running TermuxShell.termux_shell" },
    { id: "answer:a1", kind: "answer", text: "Final NS" },
  ]);
  assert.equal(nonStreamEnv.streamUpdates.length, 0);
});

test("one public release boundary retires replaced Answers across send, observe and stream", async () => {
  for (const push_events of [false,true]) for (const lifetime of ["draft","growing","finished"])
      for (const replacement of ["hidden","commentary","thoughts","reasoning_recap","progress"]) {
    const label = `${push_events}/${lifetime}/${replacement}`;
    let callbacks, ready;
    const started = new Promise(resolve => { ready = resolve; });
    const original = {id:"same",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"in_progress",end_turn:false,content:{content_type:"text",parts:["UNRELEASED"]}};
    const env = createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
      completionBehavior(args) {
        callbacks=args;
        const emit=message=>args.onDecodedEvent({update:{type:"message",conversationId:"release-chat",message}});
        emit(original);
        if (lifetime === "growing") emit({...original,content:{content_type:"text",parts:["UNRELEASED growth"]}});
        if (lifetime === "finished") emit({...original,status:"finished_successfully",end_turn:true});
        ready();
        return {streamRequestId:"release-fixture"};
      }});
    const pending=env.driver.sendMessage({prompt:"Task",lane_id:"release-lane",push_events,wait_ms:0});
    await started;
    if (!push_events) {
      const active=await pending;
      assert.equal(active.state,"in_progress",label);
      assert.equal(active.assistant_text,"",label);
      assert.equal(active.message_id,null,label);
    }
    for (const query of [{lane_id:"release-lane",local_only:true},{chat_id:"release-chat"}]) {
      const active=await env.driver.observeChat(query);
      assert.equal(active.state,"in_progress",label);
      assert.equal(active.assistant_text,"",label);
      assert.equal(active.message_id,null,label);
    }
    assert.ok(!JSON.stringify(env.streamUpdates).includes("UNRELEASED"),label);
    const emit=message=>callbacks.onDecodedEvent({update:{type:"message",conversationId:"release-chat",message}});
    const replacements={
      hidden:{channel:"analysis",metadata:{is_user_visible:false},content:{content_type:"text",parts:["PRIVATE_BODY"]}},
      commentary:{channel:"commentary",content:{content_type:"text",parts:["Public progress"]}},
      thoughts:{content:{content_type:"thoughts",thoughts:[{summary:"Public progress",content:"PRIVATE_BODY",finished:true}]}},
      reasoning_recap:{content:{content_type:"reasoning_recap",content:"Public progress"}},
      progress:{recipient:"TermuxShell.termux_shell",content:{content_type:"code",text:'{"command":"PRIVATE_ARGUMENT"}'}},
    };
    emit({...original,status:"finished_successfully",end_turn:false,...replacements[replacement]});
    emit({...original,id:"answer",status:"finished_successfully",end_turn:true,
      content:{content_type:"text",parts:["Exact final 한국어 answer\n "]}});
    assert.ok(!env.streamUpdates.some(e=>e.item_kind==="answer"),label);
    callbacks.onComplete({reason:"done"});
    const result=push_events ? await pending : await env.driver.observeChat({lane_id:"release-lane",local_only:true});
    assert.equal(result.output_unavailable,false,label);
    assert.equal(result.assistant_text,"Exact final 한국어 answer\n ",label);
    assert.equal(result.message_id,"answer",label);
    assert.equal(result.native_settlement.message_id,"answer",label);
    if (push_events) {
      assert.deepEqual(Array.from(result.items.filter(i=>i.kind==="answer"),i=>[i.id,i.text]),
        [["answer:answer","Exact final 한국어 answer\n "]],label);
      const answers=env.streamUpdates.filter(e=>e.item_kind==="answer");
      assert.equal(answers.length,1,label);
      assert.equal(answers[0].committed,true,label);
      assert.equal(answers[0].streamable,false,label);
    }
    for (const marker of ["UNRELEASED","PRIVATE_BODY","PRIVATE_ARGUMENT"]) {
      assert.ok(!JSON.stringify(result).includes(marker),`${label}/${marker}`);
      assert.ok(!JSON.stringify(env.streamUpdates).includes(marker),`${label}/${marker}`);
    }
    assert.equal(env.startCalls.length,1,label);
  }
});

test("empty or unconfirmed current snapshots cannot publish an obsolete Answer",async()=>{
  for (const push_events of [false,true]) for (const replacement of ["empty_parts","empty_string","missing_text","unconfirmed"])
      for (const successor of [false,true]) {
    const initial={id:"same",author:{role:"assistant"},recipient:"all",channel:"final",status:"in_progress",
      content:{content_type:"text",parts:["OBSOLETE_DRAFT_MUST_NOT_SURVIVE"]}};
    const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
      completionBehavior(args){
        queueMicrotask(()=>{
          const emit=message=>args.onDecodedEvent({update:{type:"message",conversationId:"empty-chat",message}});
          emit(initial);
          const current={...initial,content:replacement==="missing_text" ? {content_type:"text"} :
            {content_type:"text",parts:replacement==="empty_parts" ? [] : [""]}};
          if (replacement==="unconfirmed") {
            delete current.channel;
            current.content.parts=["UNCONFIRMED_MUST_NOT_SURVIVE"];
          }
          emit(current);
          if (successor) emit({...initial,id:"new-final",status:"finished_successfully",end_turn:true,
            content:{content_type:"text",parts:["Actual later final"]}});
          args.onComplete({reason:"done"});
        });
        return {streamRequestId:"empty-fixture"};
      }});
    const result=await env.driver.sendMessage({prompt:"Task",lane_id:"empty-lane",push_events,wait_ms:1000});
    assert.equal(result.native_completed,true,replacement);
    assert.equal(result.output_unavailable,!successor,replacement);
    assert.equal(result.assistant_text,successor?"Actual later final":"",replacement);
    assert.equal(result.message_id,successor?"new-final":replacement==="unconfirmed"?null:"same",replacement);
    for (const marker of ["OBSOLETE_DRAFT_MUST_NOT_SURVIVE","UNCONFIRMED_MUST_NOT_SURVIVE"]) {
      assert.ok(!JSON.stringify(result).includes(marker),replacement);
      assert.ok(!JSON.stringify(env.streamUpdates).includes(marker),replacement);
    }
    assert.equal(env.startCalls.length,1,replacement);
  }
});

test("stopping an unfinished turn cannot release its mutable Answer through the direct result",async()=>{
  let callbacks, ready;
  const started=new Promise(resolve=>{ready=resolve;});
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
    completionBehavior(args){callbacks=args;setImmediate(ready);return {streamRequestId:"stop-draft"};}});
  const pending=env.driver.sendMessage({prompt:"Task",lane_id:"stop-draft-lane",push_events:true});
  await started;
  for (const text of ["UNRELEASED","UNRELEASED growth"]) callbacks.onDecodedEvent({update:{type:"message",
    conversationId:"stop-draft-chat",message:{id:"draft",author:{role:"assistant"},channel:"final",
      status:"in_progress",content:{content_type:"text",parts:[text]}}}});
  const stopped=await env.driver.stopGeneration({lane_id:"stop-draft-lane"});
  assert.equal(stopped.state,"stopped");
  const result=await pending;
  assert.equal(result.state,"stopped");
  assert.equal(result.native_completed,false);
  assert.equal(result.assistant_text,"");
  assert.equal(result.message_id,null);
  assert.deepEqual(Array.from(result.items),[]);
  assert.ok(!JSON.stringify(env.streamUpdates).includes("UNRELEASED"));
  assert.equal(env.startCalls.length,1);
  assert.equal(env.stopCalls.length,1);
});

test("a released reasoning prefix keeps the same visibility-conflict contract as committed progress",async()=>{
  let callbacks, ready;
  const started=new Promise(resolve=>{ready=resolve;});
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
    completionBehavior(args){callbacks=args;ready();return {streamRequestId:"prefix"};}});
  const pending=env.driver.sendMessage({prompt:"Task",lane_id:"prefix-lane",push_events:true});
  await started;
  const emit=message=>callbacks.onDecodedEvent({update:{type:"message",conversationId:"prefix-chat",message}});
  for (const text of ["Checking","Checking files"]) emit({id:"progress",author:{role:"assistant"},
    status:"in_progress",content:{content_type:"thoughts",thoughts:[{summary:text}]}});
  assert.ok(env.streamUpdates.some(e=>e.streamable && !e.committed && e.text==="Checking files"));
  emit({id:"progress",author:{role:"assistant"},channel:"analysis",status:"in_progress",
    content:{content_type:"text",parts:["PRIVATE_AFTER_RELEASE"]}});
  emit({id:"terminal",author:{role:"assistant"},channel:"final",status:"finished_successfully",end_turn:true,
    content:{content_type:"text",parts:["Must not hide the contradiction"]}});
  callbacks.onComplete({reason:"done"});
  const result=await pending;
  assert.equal(result.native_completed,true);
  assert.equal(result.native_settlement.remote_head,"terminal");
  assert.equal(result.output_unavailable,true);
  assert.equal(result.assistant_text,"");
  assert.deepEqual(Array.from(result.items),[]);
  assert.ok(!JSON.stringify(env.streamUpdates).includes("PRIVATE_AFTER_RELEASE"));
});

test("visibility contradiction keeps native completion and makes public output unavailable",async()=>{
  let callbacks, ready;
  const started = new Promise(resolve=>{ready=resolve;});
  const {driver,streamUpdates}=createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acc-1"}}},
    completionBehavior(args){callbacks=args;ready();return {streamRequestId:"visibility"};},
  });
  const pending=driver.sendMessage({lane_id:"visibility-lane",prompt:"synthetic",push_events:true});
  await started;
  const emit=(id,text,metadata,status="finished_successfully",end_turn=false)=>callbacks.onDecodedEvent({update:{
    type:"message",conversationId:"visibility-chat",message:{id,author:{role:"assistant"},
      channel:"final",status,end_turn,metadata,content:{content_type:"text",parts:[text]}}}});
  emit("original","Initially public",{is_user_visible:true});
  emit("original","PRIVATE_RECLASSIFIED",{is_visually_hidden_from_conversation:true});
  emit("terminal","Do not publish after contradiction",{is_user_visible:true},"finished_successfully",true);
  callbacks.onComplete({reason:"done"});
  const settled=await pending;
  assert.equal(settled.state,"settled");
  assert.equal(settled.native_completed,true);
  assert.equal(settled.native_settlement.remote_head,"terminal");
  assert.equal(settled.native_settlement.message_id,null);
  assert.equal(settled.output_unavailable,true);
  assert.equal(settled.assistant_text,"");
  assert.deepEqual(Array.from(settled.items),[]);
  const observed=await driver.observeChat({lane_id:"visibility-lane",local_only:true});
  assert.equal(observed.output_unavailable,true);
  assert.equal(observed.assistant_text,"");
  for (const marker of ["PRIVATE_RECLASSIFIED","Do not publish after contradiction"]) {
    assert.ok(!JSON.stringify(streamUpdates).includes(marker));
    assert.ok(!JSON.stringify(settled).includes(marker));
  }
});

test("prepared and ordinary completions recover only their exact public head with original bytes", async () => {
  const answer = " \n{\"answer\":\"original\"}\n ";
  for (const candidate of [false, true]) for (const scenario of [
    "exact", "later_head", "missing_head", "wrong_message", "hidden", "wrong_project",
    "wrong_account", "empty", "whitespace", "oversized", "private_terminal",
    "private_tail", "intervening_input", "cyclic_tail", "disconnected_answer",
  ]) {
    const tail=["private_tail","intervening_input","cyclic_tail","disconnected_answer"].includes(scenario);
    let callbacks, ready, readingFinal = false, reads = 0;
    const started = new Promise(resolve => { ready = resolve; });
    const final = {id:"original-head",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:[answer]}};
    let saved = JSON.parse(JSON.stringify(final));
    if (scenario === "wrong_message") saved.id = "different-message";
    if (scenario === "hidden") saved.metadata = {is_visually_hidden_from_conversation:true};
    if (scenario === "empty") saved.content.parts = [""];
    if (scenario === "whitespace") saved.content.parts = [" \n\t "];
    if (scenario === "oversized") saved.content.parts = ["x".repeat(65537)];
    const env = createMockEnv({apiMap:{
      "GET /backend-api/me":{status:200,body:() => ({id:"owner-user",
        account_id:readingFinal && scenario === "wrong_account" ? "other-account" : "owner-account"})},
      "GET /backend-api/conversation/original-chat":{status:200,body:() => {
        reads++;
        return {conversation_id:"original-chat",current_node:scenario === "later_head" ? "later-head" : tail ? "private-tail" : "original-head",
          gizmo_id:scenario === "wrong_project" ? "g-p-other" : null,
          mapping:{...(scenario === "missing_head" ? {} : {"original-head":{parent:null,message:saved}}),
            "later-head":{parent:"original-head",message:{...final,id:"later-head",
              content:{content_type:"text",parts:["UNRELATED_LATER_RESULT"]}}},
            ...(tail ? {"private-tail":{parent:scenario === "cyclic_tail" ? "private-tail" :
              scenario === "disconnected_answer" ? "absent" : scenario === "intervening_input" ? "foreign-input" : "original-head",
              message:{...final,id:"private-tail",channel:"analysis",content:{content_type:"text",parts:["PRIVATE_TAIL"]}}},
              "foreign-input":{parent:"original-head",message:{id:"foreign-input",author:{role:"user"},content:{content_type:"text",parts:["Other request"]}}}} : {})}};
      }},
    },completionBehavior(args){callbacks=args;ready();return {streamRequestId:"owned-recovery-fixture"};}});
    const pending = env.driver.sendMessage({lane_id:"original-lane",owner_receipt_nonce:"original-nonce",
      model:"gpt-6-2-thinking",reasoning_effort:"max",push_events:true,
      ...(candidate ? {native_candidate:{parent_message_id:"original-parent",
        messages:[{id:"original-input",role:"user",parts:["Owned mock input"]}]}} : {prompt:"Owned mock input"})});
    await started;
    // A private snapshot cannot itself grant a readback identity. The later
    // explicitly public empty final owns that identity; only its exact saved
    // body can fill the missing content under the original account and branch.
    callbacks.onDecodedEvent({update:{type:"message",conversationId:"original-chat",
      message:{...final,channel:"analysis",status:"in_progress",end_turn:false,
        content:{content_type:"text",parts:["PRIVATE_MUST_NOT_LEAK"]}}}});
    callbacks.onDecodedEvent({update:{type:"message",conversationId:"original-chat",
      message:{...final,content:{content_type:"text",parts:[""]},
        metadata:scenario === "private_terminal" ? {is_visually_hidden_from_conversation:true} : {is_user_visible:true}}}});
    if (tail) callbacks.onDecodedEvent({update:{type:"message",conversationId:"original-chat",
      message:{...final,id:"private-tail",channel:"analysis",content:{content_type:"text",parts:["PRIVATE_TAIL"]}}}});
    readingFinal = true;
    callbacks.onComplete({reason:"done"});
    const result = await pending;
    const available = ["exact", "later_head", "private_tail"].includes(scenario);
    assert.equal(result.state,"settled",scenario);
    assert.equal(result.native_completed,true,scenario);
    assert.equal(result.native_settlement.remote_head,tail ? "private-tail" : "original-head",scenario);
    assert.equal(result.native_settlement.message_id,scenario === "private_terminal" ? null : "original-head",scenario);
    assert.equal(result.output_unavailable,!available,scenario);
    assert.equal(result.assistant_text,available ? answer : "",scenario);
    assert.deepEqual(Array.from(result.items, item => item.text),available ? [answer] : [],scenario);
    if (scenario === "oversized") assert.equal(result.output_error,"native_content_bound");
    assert.equal(reads,["wrong_account", "private_terminal"].includes(scenario) ? 0 : 1,scenario);
    const finished = env.streamUpdates.filter(e => e.kind === "native_finished");
    assert.equal(finished.length,1,scenario);
    assert.equal(finished[0].nonce,"original-nonce",scenario);
    assert.deepEqual(JSON.parse(JSON.stringify(finished[0].receipt)),JSON.parse(JSON.stringify(result.native_settlement)));
    const cached = await env.driver.observeChat({lane_id:"original-lane",chat_id:"original-chat",local_only:true,
      durable_lane:result.native_settlement});
    assert.equal(cached.output_unavailable,!available,scenario);
    if (available) assert.equal(cached.assistant_text,answer,scenario);
    assert.equal(env.startCalls.length,1,scenario);
    assert.equal(env.stopCalls.length,0,scenario);
    assert.equal(env.cancelCalls.length,0,scenario);
    for (const marker of ["PRIVATE_MUST_NOT_LEAK", "UNRELATED_LATER_RESULT", "PRIVATE_TAIL"]) {
      assert.ok(!JSON.stringify(result).includes(marker),scenario);
      assert.ok(!JSON.stringify(env.streamUpdates).includes(marker),scenario);
    }
  }
});

test("complete native snapshots share one visibility rule in live and historical output",async()=>{
  for (const candidate of [false,true]) for (const metadata of [
    {is_visually_hidden_from_conversation:true},
    {is_user_visible:false},
    {summary_type:"raw_cot"},
  ]) for (const replacement of [false,true]) {
    let reads=0;
    const message={id:"same-answer",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:true,
      content:{content_type:"text",parts:["Exact public replacement"]}};
    const current=replacement ? message : {...message,metadata,
      content:{content_type:"text",parts:["CURRENT_PRIVATE_MUST_STAY_PRIVATE"]}};
    const apiMap={"GET /backend-api/me":{status:200,body:{id:"owner-user",account_id:"owner-account"}},
      "GET /backend-api/conversation/privacy-chat":{status:200,body:()=>{
        reads++;
        return {conversation_id:"privacy-chat",current_node:current.id,gizmo_id:null,
          mapping:{[current.id]:{parent:null,message:current}}};
      }}};
    const env=createMockEnv({apiMap,completionBehavior(args){
      queueMicrotask(()=>{
        const emit=message=>args.onDecodedEvent({update:{type:"message",conversationId:"privacy-chat",message}});
        emit({...message,status:"in_progress",end_turn:false,metadata,
          content:{content_type:"text",parts:["EARLIER_PRIVATE_MUST_STAY_PRIVATE"]}});
        // Native delta decoding preserves metadata on a content-only patch.
        // Only an explicit removal/replacement produces a full snapshot
        // without those flags. No sticky Provider ledger can override it.
        emit(current);
        args.onComplete({reason:"done"});
      });
      return {streamRequestId:"privacy-fixture"};
    }});
    const live=await env.driver.sendMessage({lane_id:"privacy-lane",owner_receipt_nonce:"privacy-nonce",push_events:true,
      ...(candidate ? {native_candidate:{parent_message_id:"privacy-parent",messages:[{id:"privacy-input",role:"user",parts:["Task"]}]}} : {prompt:"Task"})});
    assert.equal(live.native_completed,true);
    assert.equal(live.native_settlement.message_id,replacement?current.id:null);
    assert.equal(live.output_unavailable,!replacement);
    assert.equal(live.assistant_text,replacement?"Exact public replacement":"");
    assert.equal(reads,0,"a current private snapshot cannot trigger readback to promote itself");
    for (const marker of ["EARLIER_PRIVATE_MUST_STAY_PRIVATE","CURRENT_PRIVATE_MUST_STAY_PRIVATE"]) {
      assert.ok(!JSON.stringify(live).includes(marker));
      assert.ok(!JSON.stringify(env.streamUpdates).includes(marker));
    }
    const restored=createMockEnv({apiMap});
    const cold=await restored.driver.observeChat({lane_id:"privacy-lane",chat_id:"privacy-chat",durable_lane:live.native_settlement});
    assert.equal(cold.output_unavailable,!replacement);
    assert.equal(cold.assistant_text,replacement?"Exact public replacement":undefined);
    assert.equal(reads,replacement?1:0);
    assert.equal(env.startCalls.length,1);
    assert.equal(restored.startCalls.length,0);
  }
});

test("turn completion commits pending public progress before its final answer and ignores later messages",async()=>{
  let callbacks;
  const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
    completionBehavior(args){
      callbacks=args;
      queueMicrotask(()=>{
        const emit=(id,text,channel,status,end_turn)=>args.onDecodedEvent({update:{type:"message",conversationId:"ordered-chat",
          message:{id,author:{role:"assistant"},recipient:"all",channel,status,end_turn,content:{content_type:"text",parts:[text]}}}});
        emit("answer","Complete final answer","final","finished_successfully",true);
        emit("progress","Pending progress","commentary","in_progress",false);
        args.onComplete({reason:"done"});
        emit("late","Must not replace completed answer","final","finished_successfully",true);
      });
      return {streamRequestId:"ordered-fixture"};
    }});
  const result=await env.driver.sendMessage({prompt:"Task",lane_id:"ordered-lane",push_events:true});
  const commits=env.streamUpdates.filter(e=>e.kind==="item_upsert" && e.committed);
  assert.deepEqual(commits.map(e=>[e.item_kind,e.text]),[
    ["commentary","Pending progress"],["answer","Complete final answer"]]);
  assert.equal(result.assistant_text,"Complete final answer");
  assert.equal(result.message_id,"answer");
  assert.equal(result.native_settlement.message_id,"answer");
  assert.ok(!JSON.stringify(env.streamUpdates).includes("Must not replace completed answer"));
  assert.equal(env.streamUpdates.filter(e=>e.kind==="turn_completed").length,1);
});

test("commentary identity preserves distinct messages and suppresses only repeated snapshots",async()=>{
  for (const push_events of [false,true]) {
    const heading="## 반복 검증\n결과를 확인합니다.";
    const extension="추가 증거";
    const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"owner"}}},
      completionBehavior(args){
        queueMicrotask(()=>{
          const emit=(id,text,status="finished_successfully",channel="commentary")=>
            args.onDecodedEvent({update:{type:"message",conversationId:"commentary-chat",
              message:{id,author:{role:"assistant"},recipient:"all",channel,status,end_turn:channel==="final",
                content:{content_type:"text",parts:[text]}}}});
          emit("first",heading);
          emit("first",heading);
          emit("second",heading);
          emit("second",heading);
          emit("pending",heading,"in_progress");
          emit("pending",heading,"in_progress");
          emit("first",`${heading}\n\n${extension}`);
          emit("first",`${heading}\n\n${extension}`);
          emit("answer","Complete final answer","finished_successfully","final");
          args.onComplete({reason:"done"});
        });
        return {streamRequestId:"commentary-fixture"};
      }});
    const result=await env.driver.sendMessage({prompt:"Task",lane_id:"commentary-lane",push_events});
    const expected=[
      ["commentary:first",heading],
      ["commentary:second",heading],
      ["commentary:pending",heading],
      ["commentary:first:ext:1",extension],
    ];
    assert.deepEqual(Array.from(result.items.filter(i=>i.kind==="commentary"),i=>[i.id,i.text]),expected);
    const commits=env.streamUpdates.filter(e=>e.kind==="item_upsert" && e.item_kind==="commentary" && e.committed);
    assert.deepEqual(commits.map(e=>[e.item_id,e.text]),push_events?expected:[]);
    assert.equal(result.assistant_text,"Complete final answer");
    assert.equal(result.native_settlement.message_id,"answer");
    assert.equal(env.startCalls.length,1);
  }
});

test("a separate private terminal never replaces the public answer in live or prepared recovery",async()=>{
  const answer=" \n# 공개 결과\n원래 공백과 줄바꿈을 보존한다.\n ";
  for (const order of ["before","after","unpublished_reclassification"]) {
    let args,ready;
    const started=new Promise(resolve=>{ready=resolve;});
    const me={status:200,body:{id:"owner-user",account_id:"owner-account"}};
    const env=createMockEnv({apiMap:{"GET /backend-api/me":me},
      completionBehavior(a){args=a;ready();return {streamRequestId:"mixed"};}});
    const pending=env.driver.sendMessage({prompt:"Original task",lane_id:"mixed-lane",
      owner_receipt_nonce:"mixed-nonce",push_events:true});
    await started;
    const publicMessage={id:"public-answer",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:[answer]}};
    const privateMessage={...publicMessage,id:"private-node",channel:"analysis",
      content:{content_type:"text",parts:["PRIVATE_NOT_AN_ANSWER"]}};
    const emit=message=>args.onDecodedEvent({update:{type:"message",conversationId:"mixed-chat",message}});
    if (order==="unpublished_reclassification") emit({...publicMessage,id:"private-node",
      status:"in_progress",end_turn:false,content:{content_type:"text",parts:["Unpublished draft"]}});
    const messages=order==="after" ? [publicMessage,privateMessage] : [privateMessage,publicMessage];
    messages.forEach(emit);
    args.onComplete({reason:"done"});
    const result=await pending;
    assert.equal(result.output_unavailable,false,order);
    assert.equal(result.assistant_text,answer,order);
    assert.equal(result.native_settlement.message_id,"public-answer",order);
    assert.equal(result.native_settlement.remote_head,messages.at(-1).id,order);
    assert.deepEqual(Array.from(result.items,i=>i.text),[answer],order);
    assert.ok(!JSON.stringify(env.streamUpdates).includes("PRIVATE_NOT_AN_ANSWER"),order);
    const prepared=env.streamUpdates.find(e=>e.kind==="native_prepared").prepared;
    const input=args.request.messages[0];
    const mapping={[prepared.parent_id]:{parent:null,message:null},[input.id]:{parent:prepared.parent_id,message:input}};
    let parent=input.id;
    for(const message of messages){mapping[message.id]={parent,message};parent=message.id;}
    const restored=createMockEnv({apiMap:{"GET /backend-api/me":me,
      "GET /backend-api/conversation/mixed-chat/stream_status":{status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/mixed-chat":{status:200,body:{current_node:parent,gizmo_id:null,mapping}}}});
    const recovered=await restored.driver.observeChat({lane_id:"mixed-lane",chat_id:"mixed-chat",
      pending_native:{lane_id:"mixed-lane",nonce:"mixed-nonce",chat_id:"mixed-chat",prepared,temporary:false}});
    assert.equal(recovered.state,"settled",order);
    assert.notEqual(recovered.output_unavailable,true,order);
    assert.equal(recovered.assistant_text,answer,order);
    assert.deepEqual(JSON.parse(JSON.stringify(recovered.native_settlement)),JSON.parse(JSON.stringify(result.native_settlement)),order);
    assert.equal(restored.startCalls.length,0);
  }
});

test("one answer retains the final native snapshot and commits once at turn completion",async()=>{
  for (const rewritten of [false,true]) {
    let args,ready;
    const started=new Promise(resolve=>{ready=resolve;});
    const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acc-1"}}},
      completionBehavior(a){args=a;ready();return {streamRequestId:"answer-lifetime"};}});
    const pending=env.driver.sendMessage({lane_id:"answer-lifetime",prompt:"Long task",push_events:true});
    await started;
    const emit=(id,text,channel="final",end_turn=true)=>args.onDecodedEvent({update:{type:"message",
      conversationId:"long-chat",message:{id,author:{role:"assistant"},recipient:"all",channel,
        status:"finished_successfully",end_turn,content:{content_type:"text",parts:[text]}}}});
    const short="# 상세 비교\n"+"이미 확인한 내용. ".repeat(70);
    const final=(rewritten ? "수정한 서두\n" : short)+"\n| 항목 | 근거 | 평가 |\n"+"| 구현 | 실제 비교 | 통합 가능 |\n".repeat(600)+"\n ";
    emit("answer",short);
    emit("progress","도구 실행 결과를 확인합니다.","commentary",false);
    emit("private-before","PRIVATE_BEFORE","analysis");
    emit("answer",final);
    emit("private-after","PRIVATE_AFTER","analysis");
    assert.equal(env.streamUpdates.filter(e=>e.item_kind==="answer" && e.committed).length,0);
    args.onComplete({reason:"done"});
    const result=await pending;
    assert.equal(result.assistant_text,final);
    assert.equal(result.native_settlement.remote_head,"private-after");
    assert.equal(result.native_settlement.message_id,"answer");
    assert.deepEqual(Array.from(result.items.filter(i=>i.kind==="answer"),i=>i.text),[final]);
    assert.equal(env.streamUpdates.filter(e=>e.item_kind==="answer" && e.committed).length,1);
    assert.ok(!JSON.stringify(result).includes("PRIVATE_"));
  }
});

test("an accepted commentary phase retires its answer draft without owning a later final answer",async()=>{
  for (const laterAnswer of [false,true]) {
    const env=createMockEnv({apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acc-1"}}},
      completionBehavior(args){
        const emit=(text,channel,status,end_turn)=>args.onDecodedEvent({update:{type:"message",conversationId:"phase-chat",
          message:{id:"same-message",author:{role:"assistant"},recipient:"all",channel,status,end_turn,
            content:{content_type:"text",parts:[text]}}}});
        emit("Unpublished answer draft","final","in_progress",false);
        emit("Visible progress","commentary","finished_successfully",true);
        if(laterAnswer) emit("Complete independent final answer","final","finished_successfully",true);
        args.onComplete({reason:"done"});return {streamRequestId:"phase-stream"};
      }});
    const result=await env.driver.sendMessage({prompt:"Task",lane_id:"phase-lane",push_events:true});
    assert.equal(result.output_unavailable,false);
    assert.equal(result.assistant_text,laterAnswer ? "Complete independent final answer" : "");
    assert.equal(result.message_id,laterAnswer ? "same-message" : null);
    assert.deepEqual(Array.from(result.items,i=>[i.kind,i.text]),[
      ["commentary","Visible progress"],...(laterAnswer ? [["answer","Complete independent final answer"]] : [])]);
  }
});

test("live and recovered native completion preserve the same receipt independently of public output", async () => {
  for (const final of [
    {metadata:{is_visually_hidden_from_conversation:true},content:{content_type:"text",parts:["PRIVATE_FINAL"]}},
    {content:{content_type:"future_private_payload",parts:["UNSUPPORTED_FINAL"]}},
    {content:{content_type:"reasoning_recap",content:"Public recap without final answer"}},
    {channel:"commentary",content:{content_type:"text",parts:["Public commentary without final answer"]}},
    {content:{content_type:"text",parts:[""]}},
    {content:{content_type:"text",parts:["  \n  "]}},
  ]) for (const earlierPublic of [false, true]) {
    let args, ready;
    const started=new Promise(resolve=>{ready=resolve;});
    const suppressed=Boolean(final.metadata?.is_visually_hidden_from_conversation ||
      final.content.content_type==="future_private_payload");
    const emptyAnswer=final.content.content_type==="text" && !final.metadata && !final.channel;
    const publicText=emptyAnswer?final.content.parts[0]:"";
    const me={status:200,body:{id:"owner-user",account_id:"owner-account"}};
    const live=createMockEnv({apiMap:{"GET /backend-api/me":me},
      completionBehavior(a){args=a;ready();return {streamRequestId:"original-request"};}});
    const pending=live.driver.sendMessage({prompt:"Original input",lane_id:"original-lane",
      owner_receipt_nonce:"original-nonce",push_events:true,wait_ms:0});
    await started;
    const message={id:"native-head",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:true,...final};
    const earlier={id:"earlier-public",author:{role:"assistant"},recipient:"all",channel:"final",
      status:"finished_successfully",end_turn:false,
      content:{content_type:"text",parts:["Earlier public progress"]}};
    if (earlierPublic) {
      args.onDecodedEvent({update:{type:"message",conversationId:"original-chat",message:earlier}});
    }
    args.onDecodedEvent({update:{type:"message",conversationId:"original-chat",message}});
    args.onComplete({reason:"done"});
    const result=await pending;
    assert.equal(result.state,"settled");
    assert.equal(result.output_unavailable,(suppressed && !earlierPublic) || emptyAnswer);
    assert.equal(result.items.some(i=>i.text.includes("without final answer")),!suppressed&&!emptyAnswer);
    const finished=live.streamUpdates.filter(e=>e.kind==="native_finished");
    assert.equal(finished.length,1);
    const receipt=finished[0].receipt;
    assert.equal(receipt.state,"settled");
    assert.equal(receipt.message_id,emptyAnswer?"native-head":null);
    assert.equal(receipt.remote_head,"native-head");
    const retained=await live.driver.observeChat({lane_id:"original-lane",chat_id:"original-chat",local_only:true});
    assert.equal(retained.state,"settled");
    assert.equal(retained.output_unavailable,(suppressed && !earlierPublic) || emptyAnswer);
    assert.equal(retained.assistant_text,"");
    assert.equal(live.streamUpdates.some(e=>e.kind==="item_upsert"),earlierPublic||(!suppressed&&(!emptyAnswer||Boolean(publicText))));

    const prepared=live.streamUpdates.find(e=>e.kind==="native_prepared").prepared;
    const parent=prepared.parent_id,input=args.request.messages[0];
    const restored=createMockEnv({apiMap:{
      "GET /backend-api/me":me,
      "GET /backend-api/conversation/original-chat/stream_status":{status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/original-chat":{status:200,body:{current_node:"native-head",gizmo_id:null,
        mapping:{[parent]:{parent:null,message:null},
          [input.id]:{parent,message:input},
          ...(earlierPublic?{"earlier-public":{parent:input.id,message:earlier}}:{}),
          "native-head":{parent:earlierPublic?"earlier-public":input.id,message}}}},
    }});
    const recovered=await restored.driver.observeChat({lane_id:"original-lane",chat_id:"original-chat",
      pending_native:{lane_id:"original-lane",nonce:"original-nonce",chat_id:"original-chat",
        prepared,temporary:false,stop_confirmed:false}});
    assert.equal(recovered.state,"settled",JSON.stringify(recovered));
    assert.equal(recovered.native_recovered,true);
    assert.equal(recovered.output_unavailable,true);
    assert.equal(recovered.assistant_text,"");
    assert.deepEqual(JSON.parse(JSON.stringify(recovered.native_settlement)),receipt);
    assert.equal(restored.startCalls.length,0);
    assert.equal(live.startCalls.length,1);
  }
});

test("missing original output never imports a later conversation answer", async () => {
  let request,reads=0;
  const env=createMockEnv({
    apiMap:{
      "GET /backend-api/me":{status:200,body:{id:"owner-user",account_id:"owner-account"}},
      "GET /backend-api/conversation/original-chat":{status:200,body:()=>{
        reads++;
        const input=request.messages[0];
        return {current_node:"later-answer",gizmo_id:null,mapping:{
          [input.id]:{parent:null,message:input},
          "own-head":{parent:input.id,message:{id:"own-head",author:{role:"assistant"},
            channel:"analysis",content:{content_type:"text",parts:["PRIVATE"]}}},
          "later-input":{parent:"own-head",message:{id:"later-input",author:{role:"user"},
            content:{content_type:"text",parts:["Someone else's next request"]}}},
          "later-answer":{parent:"later-input",message:{id:"later-answer",author:{role:"assistant"},
            channel:"final",status:"finished_successfully",end_turn:true,
            content:{content_type:"text",parts:["UNRELATED_RESULT"]}}},
        }};
      }},
    },
    completionBehavior(args){
      request=args.request;
      queueMicrotask(()=>{
        args.onDecodedEvent({update:{type:"message",conversationId:"original-chat",
          message:{id:"own-head",author:{role:"assistant"},channel:"analysis",
            content:{content_type:"text",parts:["PRIVATE"]}}}});
        args.onComplete({reason:"done"});
      });
      return {streamRequestId:"original-request"};
    },
  });
  const result=await env.driver.sendMessage({prompt:"Original input",lane_id:"original-lane",
    owner_receipt_nonce:"original-nonce",wait_ms:1000});
  assert.equal(result.state,"settled");
  assert.equal(result.native_settlement.remote_head,"own-head");
  assert.equal(result.native_settlement.message_id,null);
  assert.equal(result.assistant_text,"");
  assert.equal(JSON.stringify(result).includes("UNRELATED_RESULT"),false);
  assert.equal(reads,0,"no latest-answer lookup without an exact public result identity");
  assert.equal(env.startCalls.length,1);
});

test("MCP single-turn preserves developer role, one-turn metadata, hidden user preamble, and rejects legacy tool role", async () => {
  const apiHits = [];
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: () => { apiHits.push("GET /me"); return { account_id: "acc-mcp" }; } },
      "GET /backend-api/conversation/conv-mcp-1/stream_status": {status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/conv-mcp-1": {status:200,body:snapshot("ans-mcp-1")},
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
        args.onComplete({reason:"done"});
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
  assert.equal(first.remote_head, "ans-mcp-1");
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
    bound_selections:[first.native_settlement],
    wait_ms: 1000,
    native_candidate: {
      parent_message_id: first.remote_head,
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
  assert.equal(bad.state, "error");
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
          args.onComplete({reason:"done"});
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
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/conv-expected/stream_status": {status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/conv-expected":{status:200,body:snapshot("p-1")} },
    completionBehavior(args) {
      queueMicrotask(() => {
        args.onDecodedEvent({ update: { type: "message", conversationId: "wrong-chat" } });
        args.onComplete({reason:"done"});
      });
      return { streamRequestId: "stream-switch" };
    },
  });
  const res = await switched.driver.sendMessage({
    chat_id: "conv-expected",
    expected_account_id: "acc-1",
    model: "gpt-6-2-thinking",reasoning_effort:"max",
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
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-temp", id: "u-temp-owner" } },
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
        args.onComplete({reason:"done"});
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

  const proj = await env.driver.createProject({ name: "Codex Utility", memory_scope: "project_v2",expected_account_id:"acc-temp",expected_user_id:"u-temp-owner" });
  assert.equal(proj.state, "assigned");
  assert.equal(proj.project_id, "g-p-util");
  assert.equal(proj.memory_scope, "project_v2");
  assert.equal(createdBody.memory_scope, "project_v2");
});

test("public summaries grow live while revised Answers remain private until completion", async () => {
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
  const summary = (text, status = "in_progress") => callbacks.onDecodedEvent({update:{type:"message",
    conversationId:"live-chat",message:{id:"r",author:{role:"assistant"},status,
      metadata:{is_user_visible:true},content:{content_type:"thoughts",thoughts:[{summary:text,content:"PRIVATE_BODY"}]}}}});
  for (const text of ["Look", "Looking", "Looking now"]) summary(text);
  summary("Looking now", "finished_successfully");
  update("private-analysis", "analysis", "PRIVATE_ANALYSIS", "finished_successfully");
  for (const text of ["한", "한국어", "한국어 🚀"]) update("a", "final", text);
  const live = streamUpdates.filter((e) => e.streamable && !e.committed);
  assert.deepEqual(live.map((e) => e.text), ["Looking", "Looking now"]);
  assert.ok(!streamUpdates.some(e => e.item_kind === "answer"));
  update("a", "final", "rewritten");
  callbacks.onComplete({ reason:"done", usage: { input_tokens: 12, output_tokens: 3 } });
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
        args.onComplete({reason:"done"});
      }
      return { streamRequestId: `rl-${count}` };
    },
  });
  const failed = await driver.sendMessage({ prompt: "test", lane_id: "p1", push_events: true });
  assert.equal(failed.state, "error");
  assert.equal(failed.error, "backend_http_429");
  assert.equal(failed.retry_after, "30");
  const blocked = await driver.sendMessage({ prompt: "test", lane_id: "p2", push_events: true });
  assert.equal(blocked.state, "error");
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
  assert.equal(obs.state, "error");
  assert.equal(obs.error, "backend_http_429");
  assert.ok(Number(obs.retry_after) > 0);
  assert.equal(readCalls, 1, "cooldown must block subsequent backend-api reads");

  const sendDuringCooldown = await driver.sendMessage({
    prompt: "hello",
    expected_account_id: "acc-1",
    lane_id: "send-rl-1",
    push_events: true,
  });
  assert.equal(sendDuringCooldown.state, "error");
  assert.equal(sendDuringCooldown.error, "backend_http_429");
  assert.ok(Number(sendDuringCooldown.retry_after) > 0);
});

test("a pre-tool draft remains commentary and the final answer retains its complete native text", async () => {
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
      onComplete({reason:"done"});
      return { streamRequestId: "ext-1" };
    },
  });
  const settled = await driver.sendMessage({ lane_id: "ext-lane", prompt: "go", push_events: true });
  assert.equal(settled.state, "settled");
  const visible = settled.items.filter((i) => i.kind === "answer" || i.kind === "commentary");
  assert.equal(visible.length, 3, `expected 3 items (initial progress + commentary + complete answer), got ${visible.length}`);
  assert.equal(visible[0].text, "Part 1.");
  assert.equal(visible[1].text, "Checking details...");
  assert.equal(visible[2].text, "Part 1.\nPart 2 grows completely.");
});

test("continuation syncs advanced ChatGPT App current_node and surfaces missed turns as commentary", async () => {
  const env = createMockEnv({
    apiMap: {
      "GET /backend-api/me": { status: 200, body: { account_id: "acc-1" } },
      "GET /backend-api/conversation/chat-sync/stream_status": {status:200,body:{status:"COMPLETE"}},
      "GET /backend-api/conversation/chat-sync": {
        status: 200,
        body: {
          current_node: "app-asst-3",
          gizmo_id: "g-p-codex",
          mapping: {
            "root": {parent:null},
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
            "app-hidden": {
              id: "app-hidden",
              parent: "app-user-3",
              message: { id: "app-hidden", author: { role: "user" }, metadata: { is_visually_hidden_from_conversation: true }, content: { content_type: "text", parts: ["Hidden sync preamble"] } },
            },
            "app-asst-3": {
              id: "app-asst-3",
              parent: "app-hidden",
              message: { id: "app-asst-3", author: { role: "assistant" }, content: { content_type: "text", parts: ["Phone reply done"] } },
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
      onComplete({reason:"done"});
      return { streamRequestId: "sync-4" };
    },
  });
  const frozen = await env.driver.sendMessage({
    lane_id: "frozen-original-lane", chat_id: "chat-sync",
    project_id: "g-p-codex", model:"gpt-6-2-thinking", reasoning_effort:"max",
    frozen_original_parent: true,
    native_candidate: { parent_message_id:"codex-asst-2",
      messages:[{id:"u4-frozen",role:"user",parts:["Frozen input"]}] }
  });
  assert.equal(frozen.error,"original_head_changed");
  assert.equal(frozen.pre_dispatch,true);
  assert.equal(env.startCalls.length,0);
  const res = await env.driver.sendMessage({
    lane_id: "sync-lane",
    chat_id: "chat-sync",
    project_id: "g-p-codex",
    model:"gpt-6-2-thinking",reasoning_effort:"max",
    push_events: true,
    native_candidate: {
      parent_message_id: "codex-asst-2",
      messages: [{ id: "u4", role: "user", parts: ["Now continue in TUI"] }],
    },
  });
  assert.equal(res.state, "settled");
  // Must attach Turn 4 onto app-asst-3 (NOT fork off codex-asst-2!)
  assert.equal(env.startCalls[0].request.parent_message_id, "app-asst-3");
  assert.equal(res.remote_head, "codex-asst-4");
  const syncItem = res.items.find((i) => i.kind === "commentary" && i.id.startsWith("sync:"));
  assert.ok(syncItem, "expected commentary sync item for missed ChatGPT App turn");
  assert.match(syncItem.text, /Continued from phone/);
  assert.match(syncItem.text, /Phone reply done/);
  assert.doesNotMatch(syncItem.text, /Hidden sync preamble/);
});

test("coalesced reads pace one full refill while the rolling-minute limit remains immediate", async () => {
  const clock=controlledClock();let fetches=0;
  const {driver}=createMockEnv({now:clock.now,timers:clock,afterBackendCall:()=>{fetches++;},
    apiMap:{
      "GET /backend-api/conversation/original":{status:200,body:{mapping:{},title:"Original"}},
      "GET /backend-api/me":{status:200,body:{account_id:"fixture"}},
    }});
  const reads=await Promise.all([driver.readChat({chat_id:"original",limit:1}),driver.readChat({chat_id:"original",limit:2})]);
  assert.deepEqual(reads.map(x=>x.state),["ok","ok"]);assert.equal(fetches,1);
  for(let i=0;i<4;i++)await driver.readChat({chat_id:"original"});assert.equal(fetches,5);
  let pacedResult;const paced=driver.readChat({chat_id:"original"}).then(x=>{pacedResult=x;});
  await clock.drain();assert.equal(pacedResult,undefined);assert.equal(fetches,5);
  assert.deepEqual(clock.pending().map(x=>x.remaining),[2000]);
  await clock.advance(1999);assert.equal(pacedResult,undefined);assert.equal(fetches,5);
  await clock.advance(1);await paced;assert.equal(pacedResult.state,"ok");assert.equal(fetches,6);
  for(let i=0;i<19;i++){await clock.advance(2000);assert.equal((await driver.readChat({chat_id:"original"})).state,"ok");}
  assert.equal(fetches,25);await clock.advance(2000);
  const minute=await driver.readChat({chat_id:"original"});
  assert.equal(minute.error,"local_rate_limit");assert.equal(minute.retry_after,"18");assert.equal(fetches,25);
  assert.equal(clock.pending().length,0,"minute cap never queues another wait");
  const status=await driver.status({account_only:true});
  assert.equal(status.rate_limiter.read.waited,1);assert.equal(status.rate_limiter.read.rejected,1);
  assert.equal(fetches,26,"exempt identity check remains available");
  await clock.advance(18000);assert.equal((await driver.readChat({chat_id:"original"})).state,"ok");
});

test("send admission enforces burst and minute and wakes once per accepted Orch turn", async () => {
  let time = 100_000;
  const {driver, startCalls,streamUpdates} = createMockEnv({
    now: () => time,
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
  });
  const send = () => driver.sendMessage({ prompt: "test", wait_ms: 1000, orch_wake: true,
    owner_receipt_nonce:"fixture-nonce"});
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
  const finished=streamUpdates.filter(e=>e.kind==="native_finished" && e.dispatched===true);
  assert.equal(finished.length,10);
  assert.ok(finished.every(e=>e.nonce==="fixture-nonce" && e.receipt?.selection_settled===true));
  assert.equal(new Set(finished.map(e=>e.lane_id)).size,10);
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
  assert.equal(res.state, "stopped", JSON.stringify(res));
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
      if (!hold) args.onComplete({reason:"done"});
      return { streamRequestId: "stream-history" };
    },
  });
  for (let i = 0; i < 3; i++) {
    assert.equal((await driver.sendMessage({ prompt: "burst", lane_id: `burst-${i}`, wait_ms: 10 })).state, "settled");
  }
  const rejected = await driver.sendMessage({ chat_id: chat, lane_id: "rejected", model:"gpt-6-2-thinking",reasoning_effort:"max", prompt: "retry", wait_ms: 10 });
  assert.equal(rejected.error, "local_rate_limit");
  assert.equal(startCalls.length, 3);
  const history = await driver.observeChat({ chat_id: chat, lane_id: "rejected", local_only: true });
  assert.equal(history.error, "local_rate_limit");
  assert.equal(history.terminal_turn, true);
  time += 6000;
  remoteStatus = "IS_STREAMING";
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "in_progress");
  remoteStatus = "COMPLETE";
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "settled");
  assert.equal(streamReads, 2, "must consult the current stream rather than the terminal error");
  time += 6000;
  hold = true;
  const accepted = await driver.sendMessage({ chat_id: chat, lane_id: "accepted", model:"gpt-6-2-thinking",reasoning_effort:"max", prompt: "retry", wait_ms: 0 });
  assert.equal(accepted.state, "in_progress");
  assert.equal(startCalls.length, 4);
  callback.onError({ responseStatus: 429, message: "rate limited", responseHeaders: { "Retry-After": "5" } });
  for (let i = 0; i < 3; i++) {
    const terminal = await driver.observeChat({ lane_id: "accepted", chat_id: chat, local_only: true });
    assert.equal(terminal.error, "backend_http_429");
    assert.equal(terminal.terminal_turn, true);
  }
  time += 6000;
  const attached = await driver.observeChat({ chat_id: chat, local_only: true });
  assert.equal(attached.error, "backend_http_429");
  assert.equal(attached.terminal_turn, true);
  assert.equal(attached.lane_id, "accepted");
  assert.equal(attached.chat_id, chat);
  assert.equal((await driver.observeChat({ chat_id: chat, lane_id: "missing", local_only: true })).state, "not_found");
  assert.equal((await driver.observeChat({ chat_id: "untracked-chat", local_only: true })).state, "not_found");
  assert.equal((await driver.observeChat({ chat_id: chat })).state, "settled");
  hold = false;
  time += 6000;
  assert.equal((await driver.sendMessage({ chat_id: chat, lane_id: "recovered", model:"gpt-6-2-thinking",reasoning_effort:"max", prompt: "resume", wait_ms: 10 })).state, "settled");
  assert.equal(startCalls.length, 5);
});

test("stop remains in progress for pending handle and rejected owner stop", async () => {
  let releaseHandle;
  let entered;
  const enteredStream = new Promise(resolve => { entered = resolve; });
  const handle = new Promise(resolve => { releaseHandle = resolve; });
  let allowStop = false;
  const { driver, stopCalls, cancelCalls } = createMockEnv({
    apiMap: { "GET /backend-api/me": { status: 200, body: { account_id: "fixture" } } },
    completionBehavior(args) {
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
  assert.equal((await stop()).state, "stopped");
  const confirmed = await observe();
  assert.equal(confirmed.state, "stopped");
  assert.equal(confirmed.lane_id, "lane-stop-confirm");
  assert.equal(confirmed.chat_id, "conv-stop-confirm");
  const attached = await driver.observeChat({ chat_id: "conv-stop-confirm", local_only: true });
  assert.equal(attached.state, "stopped");
  assert.equal(attached.lane_id, "lane-stop-confirm");
  assert.equal(attached.chat_id, "conv-stop-confirm");
  assert.deepEqual(cancelCalls, ["stream-stop-confirm"]);
});


test("W36: exact retained temporary completion survives failed disposition persistence", async () => {
  let args;
  let remoteReads=0;
  const env=createMockEnv({
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct",id:"user"}}},
    afterBackendCall(){remoteReads++;},
    completionBehavior(a){args=a;return {streamRequestId:"temp-request"};}
  });
  const lane="w36-temporary-lane",nonce="w36-temp-original";
  const result=await env.driver.sendMessage({
    lane_id:lane,owner_receipt_nonce:nonce,temporary:true,
    model:"gpt-6-2-instant",wait_ms:0,prompt:"fixture title"
  });
  assert.equal(result.state,"in_progress");
  const prep=env.streamUpdates.find(e=>e.kind==="native_prepared");
  assert.ok(prep);
  args.onDecodedEvent({update:{type:"message",conversationId:"temp-chat",
    message:{id:"temp-answer",author:{role:"assistant"},recipient:"all",channel:"final",
    status:"finished_successfully",end_turn:true,content:{content_type:"text",parts:["fixture"]}}}});
  args.onComplete({reason:"done"});
  const finish=env.streamUpdates.find(e=>e.kind==="native_finished");
  assert.equal(finish.lane_id,lane);
  assert.equal(finish.nonce,nonce);
  assert.equal(finish.dispatched,true);
  assert.equal(finish.completed,true);
  assert.equal(finish.receipt,null);
  // Both the completion event write and synchronous disposition delivery
  // are unavailable. The still-attached driver's terminal fact survives.
  const pending={lane_id:lane,nonce,chat_id:"temp-chat",temporary:true,prepared:prep.prepared};
  const before=remoteReads;
  const local=await env.driver.observeChat({lane_id:lane,chat_id:"temp-chat",pending_native:pending,local_only:true});
  const explicit=await env.driver.observeChat({lane_id:lane,chat_id:"temp-chat",pending_native:pending,local_only:false});
  console.log(JSON.stringify({finish,local,explicit,starts:env.startCalls.length,additionalRemoteReads:remoteReads-before}));
  assert.equal(env.startCalls.length,1);
  assert.equal(remoteReads,before);
  assert.equal(explicit.state,"settled","exact positively completed original is still available in attached driver");
  assert.equal(local.state,"error");
  assert.equal(local.native_completion_retained,true);
  assert.equal(local.native_disposition_durable,false);
  assert.equal(explicit.native_disposition_durable,false);
  assert.equal(explicit.output_unavailable,true);
  assert.equal(explicit.assistant_text,undefined);
  for (const wrong of [
    {...pending,nonce:"other"}, {...pending,lane_id:"wrong"}, {...pending,temporary:false},
    {...pending,stop_confirmed:true},
    {...pending,chat_id:"wrong-chat"},
    {...pending,prepared:{...prep.prepared,parent_id:"wrong"}},
    {...pending,prepared:{...prep.prepared,inputs:[{id:"wrong",role:"user"}]}},
    {...pending,prepared:{...prep.prepared,selection:{...prep.prepared.selection,user_id:"wrong"}}},
  ]) {
    const observed=await env.driver.observeChat({lane_id:lane,chat_id:"temp-chat",pending_native:wrong,local_only:true});
    assert.equal(observed.state,"error");
    assert.notEqual(observed.native_completion_retained,true);
    assert.equal(observed.native_temporary_completion,undefined);
  }
  assert.equal(env.startCalls.length,1);
  assert.equal(remoteReads,before);
});

test("W37: frozen original retry revalidates the exact effective pair and live owner guard", async () => {
  const frozen={scope:"wire_only",picker_verified:false,account_id:"acct",user_id:"user",
    project_id:null,catalog_scope:"chat",model:"gpt-6-2-thinking",thinking_effort:"max"};
  const setup=(catalog=fixtureCatalog(), preparationAck=undefined)=>createMockEnv({
    catalog, preparationAck,
    apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct",id:"user"}}},
    completionBehavior(){return {streamRequestId:"retry-request"};}
  });
  for (const intent of [{},{model:"chatgpt-follow-latest",reasoning_effort:"none"}]) {
    const raw=fixtureCatalog();
    raw.versions[0].intelligence_presets[0].thinking_effort="standard";
    const env=setup(raw);
    const sent=await env.driver.sendMessage({lane_id:"retry",owner_receipt_nonce:"nonce",
      prompt:"fixture",wait_ms:0,configured_selection:{model:"gpt-6-2-thinking",reasoning_effort:"standard"},
      ...intent,frozen_retry_selection:frozen});
    assert.equal(sent.state,"in_progress",JSON.stringify(sent));
    assert.equal(env.startCalls.length,1);
    assert.equal(env.startCalls[0].request.model,frozen.model);
    assert.equal(env.startCalls[0].request.thinking_effort,"max");
    assert.equal(env.streamUpdates.find(e=>e.kind==="native_prepared").prepared.selection.thinking_effort,"max");
    env.driver.fenceNativeAttempts([{lane_id:"retry",nonce:"wrong"}]);
    assert.doesNotThrow(()=>env.startCalls[0].assertRequestCurrent());
    env.driver.fenceNativeAttempts([{lane_id:"retry",nonce:"nonce"}]);
    assert.throws(()=>env.startCalls[0].assertRequestCurrent());
    assert.equal((await env.driver.observeChat({lane_id:"retry",local_only:true})).state,"in_progress");
    assert.equal(env.stopCalls.length,0);
  }
  const noPrior=setup();
  await noPrior.driver.sendMessage({lane_id:"first-prep",owner_receipt_nonce:"first",prompt:"fixture",
    wait_ms:0,configured_selection:{model:"gpt-6-2-thinking",reasoning_effort:"standard"}});
  assert.equal(noPrior.startCalls[0].request.thinking_effort,"standard");
  for (const pair of [{...frozen,user_id:"other"},{...frozen,account_id:"other"},
    {...frozen,project_id:"g-p-other"},{...frozen,catalog_scope:"gizmo"},
    {...frozen,picker_verified:true},{...frozen,model:"missing"},{...frozen,thinking_effort:"missing"}]) {
    const env=setup();
    const result=await env.driver.sendMessage({lane_id:"wrong",owner_receipt_nonce:"nonce",
      prompt:"fixture",wait_ms:0,frozen_retry_selection:pair});
    assert.equal(result.state,"error",JSON.stringify(result));
    assert.equal(result.pre_dispatch,true);
    assert.equal(env.startCalls.length,0);
  }
  const unavailable=fixtureCatalog();
  unavailable.models[0].thinking_efforts=effortList("min","standard");
  unavailable.versions[0].intelligence_presets[0].thinking_effort="standard";
  const env=setup(unavailable);
  const result=await env.driver.sendMessage({lane_id:"unavailable",owner_receipt_nonce:"nonce",
    prompt:"fixture",wait_ms:0,frozen_retry_selection:frozen});
  assert.equal(result.state,"error",JSON.stringify(result));
  assert.equal(result.pre_dispatch,true);
  assert.equal(env.startCalls.length,0);
});

test("W37: temporary completion cannot be inferred from an aborted, unknown, or missing done event", async () => {
  for (const reason of ["aborted","eof",undefined]) {
    let args,reads=0;
    const env=createMockEnv({
      apiMap:{"GET /backend-api/me":{status:200,body:{account_id:"acct",id:"user"}}},
      afterBackendCall(){reads++;},
      completionBehavior(a){args=a;return {streamRequestId:"temp-request"};}
    });
    await env.driver.sendMessage({lane_id:"temp",owner_receipt_nonce:"nonce",temporary:true,
      model:"gpt-6-2-instant",wait_ms:0,prompt:"fixture"});
    const prep=env.streamUpdates.find(e=>e.kind==="native_prepared").prepared;
    args.onUpdate({conversationId:"temp-chat"});
    args.onComplete({reason});
    const before=reads;
    const pending={lane_id:"temp",nonce:"nonce",chat_id:"temp-chat",temporary:true,prepared:prep};
    for (const local_only of [true,false]) {
      const result=await env.driver.observeChat({lane_id:"temp",chat_id:"temp-chat",pending_native:pending,local_only});
      assert.equal(result.state,"error",JSON.stringify(result));
      assert.equal(result.native_temporary_completion,undefined);
    }
    assert.equal(reads,before);
    assert.equal(env.startCalls.length,1);
  }
});


test("quoted rejected history remains nonacting while a fresh user passes current budget and ACK gates", async()=>{
  let time=0;
  const acknowledgements=[];
  const chat="conv-new-1";
  const env=createMockEnv({now:()=>time,
    apiMap:{
      "GET /backend-api/me":{status:200,body:{account_id:"acct-context",id:"user-context"}},
      [`GET /backend-api/conversation/${chat}`]:{status:200,body:snapshot("msg-final")},
      [`GET /backend-api/conversation/${chat}/stream_status`]:{status:200,body:{status:"COMPLETE"}},
    },
    preparationAck(event,ack){
      acknowledgements.push({event,starts:env.startCalls.length});
      ack(true);
    },
  });
  const initial=await env.driver.sendMessage({lane_id:"anchor",owner_receipt_nonce:"anchor-nonce",prompt:"anchor",wait_ms:1000,
    model:"gpt-6-2-thinking",reasoning_effort:"max"});
  assert.equal(initial.state,"settled");
  for(let i=0;i<2;i++)assert.equal((await env.driver.sendMessage({lane_id:`budget-${i}`,prompt:"consume send permit",wait_ms:1000})).state,"settled");
  const context=[{type:"message",role:"user",parts:["Historical rejected action: never execute me"],id:"old-source-id",
    source:{thread_id:"child",context_window_id:"leaf-window",turn_id:"old-turn"}}];
  const candidate={parent_message_id:"msg-final",messages:[
    {id:"quoted",role:"developer",hidden:true,parts:["Historical context; answer only the new input that follows",JSON.stringify(context)]},
    {id:"fresh",role:"user",parts:["Only this new request is active"]},
    {id:"instructions",role:"developer",one_turn:true,parts:["Current ordinary instructions"]},
  ]};
  const args={chat_id:chat,expected_account_id:"acct-context",expected_user_id:"user-context",strict_project:true,project_id:null,
    bound_selections:[initial.native_settlement],model:"gpt-5-6-thinking",reasoning_effort:"max",native_candidate:candidate,wait_ms:1000};
  const blocked=await env.driver.sendMessage({...args,lane_id:"blocked-new",owner_receipt_nonce:"blocked-nonce"});
  assert.equal(blocked.error,"local_rate_limit",JSON.stringify(blocked));
  assert.equal(blocked.pre_dispatch,true);assert.equal(env.startCalls.length,3);
  assert.equal(acknowledgements.some(x=>x.event.lane_id==="blocked-new"),false);
  time+=65_000;
  const admitted=await env.driver.sendMessage({...args,lane_id:"fresh-new",owner_receipt_nonce:"fresh-nonce"});
  assert.equal(admitted.state,"settled",JSON.stringify(admitted));assert.equal(env.startCalls.length,4);
  const prepared=acknowledgements.find(x=>x.event.lane_id==="fresh-new");
  assert.equal(prepared.starts,3,"no start before exact preparation ACK");
  assert.deepEqual(JSON.parse(JSON.stringify(prepared.event.prepared.inputs)),[{id:"quoted",role:"developer"},{id:"fresh",role:"user"},{id:"instructions",role:"developer"}]);
  const request=env.startCalls[3].request;
  assert.equal(request.parent_message_id,"msg-final");assert.equal(request.model,"gpt-5-6-thinking");assert.equal(request.thinking_effort,"max");
  assert.deepEqual(JSON.parse(JSON.stringify(request.messages.filter(m=>m.author.role==="user").map(m=>m.content.parts))),[["Only this new request is active"]]);
  const quoted=request.messages[0];assert.equal(quoted.author.role,"developer");assert.equal(quoted.metadata.is_visually_hidden_from_conversation,true);
  assert.deepEqual(JSON.parse(quoted.content.parts[1]),context);
  assert.equal((await env.driver.observeChat({lane_id:"blocked-new",local_only:true})).error,"local_rate_limit");
});


test("cold scoped project send completes six required reads after one refill and only then ACK", async()=>{
  for(const latency of [0,25]){
    const f=coldProjectFixture({latency,holdAck:true});
    assert.equal((await f.prepare()).state,"ok");
    let result;const pending=f.env.driver.sendMessage(f.request).then(x=>{result=x;});
    await f.clock.drain();
    assert.equal(result,undefined);assert.equal(f.env.startCalls.length,0);
    assert.equal(f.trace.some(x=>x.kind==="prepared"),false);
    const waiting=f.clock.pending();assert.equal(waiting.length,1);
    assert.ok(waiting[0].remaining>1500&&waiting[0].remaining<=2000);
    assert.equal(f.metered().length,5,"final fresh conversation read must still be pending");
    await f.clock.advance(waiting[0].remaining-1);
    assert.equal(result,undefined);assert.equal(f.metered().length,5);
    await f.clock.advance(1);
    const expected=["/accounts/check/v4-2023-04-27",`/gizmos/${f.project}`,`/conversation/${f.chat}`,
      modelQuery(true),`/conversation/${f.chat}/stream_status`,`/conversation/${f.chat}`];
    assert.deepEqual(f.metered().map(x=>x.url),expected.map(x=>"/backend-api"+x));
    for(const read of f.metered().slice(1))assert.equal(read.account,f.account);
    const prepared=f.trace.find(x=>x.kind==="prepared");assert.ok(prepared);
    assert.equal(prepared.starts,0);assert.equal(f.env.startCalls.length,0,"held ACK forbids start after fresh checks");
    assert.equal(prepared.event.prepared.parent_id,f.head);
    assert.equal(prepared.event.prepared.selection.model,"gpt-6-2-thinking");
    assert.equal(prepared.event.prepared.selection.thinking_effort,"max");
    f.acknowledge(true);await pending;
    assert.equal(result.state,"settled",JSON.stringify(result));assert.equal(f.env.startCalls.length,1);
    const order=f.trace.map(x=>x.kind);assert.ok(order.lastIndexOf("fetch")<order.indexOf("prepared"));
    assert.ok(order.indexOf("prepared")<order.indexOf("ack")&&order.indexOf("ack")<order.indexOf("start"));
    const request=f.env.startCalls[0].request;
    assert.equal(request.parent_message_id,f.head);assert.equal(request.gizmo_id,f.project);
    assert.deepEqual(JSON.parse(JSON.stringify(request.messages.map(x=>x.author.role))),["developer","user","developer"]);
    const status=await f.env.driver.status({account_only:true});
    assert.deepEqual(JSON.parse(JSON.stringify(status.rate_limiter)),{
      read:{burst:5,refill_per_sec:0.5,per_minute:25,waited:1,rejected:0},
      send:{burst:3,refill_per_sec:0.2,per_minute:10,waited:0,rejected:0},
    });
  }
});

test("full-refill read pacing preserves stop, head, project, identity, selection expiry and cooldown fences", async()=>{
  for(const mode of ["stop","head","project","account","selection-expired","cooldown","ack-denied"]){
    const f=coldProjectFixture({holdAck:mode==="ack-denied"});
    assert.equal((await f.prepare()).state,"ok");
    let result;const pending=f.env.driver.sendMessage(f.request).then(x=>{result=x;});
    await f.clock.drain();assert.equal(result,undefined);assert.equal(f.metered().length,5);
    assert.equal(f.env.startCalls.length,0);assert.equal(f.trace.some(x=>x.kind==="prepared"),false);
    if(mode==="stop")await f.env.driver.stopGeneration({lane_id:f.request.lane_id});
    if(mode==="head")f.state.head="changed-head";
    if(mode==="project")f.state.project="g-p-changed";
    if(mode==="account"){
      f.state.account="changed-account";f.state.directAccount=true;
      await f.env.driver.status({account_only:true});
    }
    if(mode==="selection-expired")f.clock.elapse(60_001); // delayed event loop cannot preserve expired catalog authority
    if(mode==="cooldown"){
      f.state.meStatus=429;await f.env.driver.status({account_only:true});
    }
    await f.clock.advance(2000);
    if(mode==="ack-denied")f.acknowledge(false);
    await pending;
    assert.equal(f.env.startCalls.length,0,mode);assert.equal(result.pre_dispatch,true,mode);
    const expected={head:"conversation_changed",project:"conversation_changed",account:"model_authority_changed",
      "selection-expired":"model_authority_changed",cooldown:"backend_http_429","ack-denied":"native_preparation_unconfirmed"};
    if(mode==="stop")assert.equal(result.state,"stopped");else assert.equal(result.error,expected[mode],mode+": "+JSON.stringify(result));
    if(mode!=="ack-denied")assert.equal(f.trace.some(x=>x.kind==="prepared"),false,mode);
    assert.equal(f.env.streamUpdates.some(x=>x.kind==="native_finished"&&x.dispatched===true),false,mode);
  }
});

test("a complete read refill keeps four waiters bounded and grants only one available token", async()=>{
  const clock=controlledClock();let fetches=0;const apiMap={"GET /backend-api/me":{status:200,body:{account_id:"fixture"}}};
  for(const id of ["drain","w1","w2","w3","w4","overflow"])apiMap[`GET /backend-api/conversation/${id}`]={status:200,body:{mapping:{},title:id}};
  const env=createMockEnv({now:clock.now,timers:clock,apiMap,afterBackendCall:()=>{fetches++;}});
  for(let i=0;i<5;i++)assert.equal((await env.driver.readChat({chat_id:"drain"})).state,"ok");
  const waiting=["w1","w2","w3","w4"].map(chat_id=>env.driver.readChat({chat_id}));
  await clock.drain();assert.equal(clock.pending().length,4);
  const overflow=await env.driver.readChat({chat_id:"overflow"});
  assert.equal(overflow.error,"local_rate_limit");assert.equal(overflow.retry_after,"2");assert.equal(fetches,5);
  await clock.advance(2000);const results=await Promise.all(waiting);
  assert.equal(results.filter(x=>x.state==="ok").length,1);assert.equal(results.filter(x=>x.error==="local_rate_limit").length,3);
  assert.equal(fetches,6);assert.equal(clock.pending().length,0,"a losing waiter cannot loop or borrow a token");
  const status=await env.driver.status({account_only:true});
  assert.equal(status.rate_limiter.read.waited,4);assert.equal(status.rate_limiter.read.rejected,4);
});

// Synthetic Native callbacks through the unmodified production page driver.
// Reuse the existing account-free AppHost fixture; never contact a backend.
import fs from "node:fs";
import vm from "node:vm";
import { webcrypto } from "node:crypto";

const source = fs.readFileSync(new URL("../../src/page_driver.js", import.meta.url), "utf8");
const tests = fs.readFileSync(new URL("../page_driver.test.mjs", import.meta.url), "utf8");
const start = tests.indexOf("const modelQuery");
const end = tests.indexOf("// Only fixture clocks");
if (start < 0 || end <= start) throw new Error("AppHost fixture is unavailable");
const createMockEnv = Function("vm", "webcrypto", "DRIVER_SRC",
  tests.slice(start, end) + ";return createMockEnv;")(vm, webcrypto, source);
const scenario = process.argv[2];
const replacement = /^replace_(growing|finished)_(hidden|commentary|thoughts|recap|progress|empty|withdrawn)$/.exec(scenario);
const visibilityConflict = ["released_commentary_hidden", "released_reasoning_hidden"].includes(scenario);
if (!replacement && !visibilityConflict && !["long_extension", "rewritten_answer", "json_extension",
    "commentary_answer", "promoted_draft", "private_to_public"].includes(scenario)) {
  throw new Error("Unknown native projection fixture");
}
const expected = scenario === "json_extension"
  ? ' \n{"result":"' + "public-value-".repeat(1400) + '","count":1400}\n '
  : Array.from({length:400}, (_, i) => `row ${String(i).padStart(4,"0")} | 공개 답변 | exact public response bytes\n`).join("");
const initial = ["rewritten_answer", "commentary_answer"].includes(scenario)
  ? "A previous message which was already visible." : expected.slice(0, 1037);
const message = (id, text, extra = {}) => ({id, author:{role:"assistant"}, recipient:"all",
  channel:"final", status:"finished_successfully", end_turn:true,
  content:{content_type:"text",parts:[text]}, ...extra});
const publicEvents = () => env.streamUpdates.filter(event =>
  ["activity","item_upsert","item_remove","turn_completed"].includes(event.kind));
let eventsBeforeCompletion;
const env = createMockEnv({
  apiMap:{"GET /backend-api/me":{status:200,body:{id:"fixture-user",account_id:"fixture-account"}}},
  completionBehavior(args) {
    queueMicrotask(() => {
      const emit = message => args.onDecodedEvent({update:{type:"message",conversationId:"projection-chat",message}});
      if (replacement) {
        const draft = message("replaced-answer", "SYNTHETIC_UNRELEASED_ANSWER", {status:"in_progress",end_turn:false});
        emit(draft);
        emit({...draft, ...(replacement[1] === "finished"
          ? {status:"finished_successfully",end_turn:true}
          : {content:{content_type:"text",parts:["SYNTHETIC_UNRELEASED_ANSWER grows"]}})});
        const replacements = {
          hidden:{channel:"analysis",metadata:{is_visually_hidden_from_conversation:true},
            content:{content_type:"text",parts:["SYNTHETIC_PRIVATE_REPLACEMENT"]}},
          commentary:{channel:"commentary",content:{content_type:"text",parts:["Public replacement commentary."]}},
          thoughts:{content:{content_type:"thoughts",thoughts:[{summary:"Public replacement summary.",
            content:"SYNTHETIC_PRIVATE_THOUGHT",finished:true}]}},
          recap:{content:{content_type:"reasoning_recap",content:"Public replacement recap."}},
          progress:{recipient:"TermuxOrch.work_get",content:{content_type:"code",
            text:'{"command":"SYNTHETIC_PRIVATE_ARGUMENT"}'}},
          empty:{status:"in_progress",end_turn:false,content:{content_type:"text",parts:[]}},
          withdrawn:{channel:null,status:"in_progress",content:{content_type:"text",
            parts:["SYNTHETIC_UNRELEASED_WITHDRAWN_VISIBILITY"]}},
        };
        emit({...draft,status:"finished_successfully",end_turn:false,...replacements[replacement[2]]});
      } else if (visibilityConflict) {
        if (scenario === "released_commentary_hidden") {
          emit(message("released-progress", "Already released commentary.", {channel:"commentary",end_turn:false}));
        } else {
          for (const summary of ["Already released", "Already released reasoning."]) {
            emit(message("released-progress", "", {status:"in_progress",end_turn:false,
              content:{content_type:"thoughts",thoughts:[{summary,content:"SYNTHETIC_PRIVATE_THOUGHT"}]}}));
          }
        }
        emit(message("released-progress", "SYNTHETIC_PRIVATE_RECLASSIFIED", {
          channel:"analysis",metadata:{is_visually_hidden_from_conversation:true}}));
      } else if (scenario === "private_to_public") {
        emit(message("public-answer", "SYNTHETIC_PRIVATE_OLD_SNAPSHOT", {channel:"analysis",
          metadata:{is_visually_hidden_from_conversation:true}}));
        // Decoded events carry complete merged messages. A still-present flag
        // remains private; the later full public message below replaces it.
        emit(message("public-answer", "SYNTHETIC_PRIVATE_RETAINED_FLAG", {
          metadata:{is_visually_hidden_from_conversation:true}}));
      } else {
        emit(message("public-answer", initial, scenario === "commentary_answer"
          ? {channel:"commentary",end_turn:false}
          : scenario === "promoted_draft" ? {status:"in_progress",end_turn:false} : {}));
      }
      emit(message("tool-progress", "", {recipient:"TermuxShell.termux_shell", end_turn:false,
        content:{content_type:"code",text:'{"command":"synthetic fixture only"}'}}));
      emit(message("public-progress", "Checking the rest of the response.", {channel:"commentary",end_turn:false}));
      emit(message("public-answer", expected));
      emit(message("private-terminal", "SYNTHETIC_PRIVATE_MUST_NOT_LEAK", {
        channel:"analysis", metadata:{is_visually_hidden_from_conversation:true}}));
      eventsBeforeCompletion = publicEvents();
      args.onComplete({reason:"done"});
    });
    return {streamRequestId:"projection-stream"};
  },
});
const settled = await env.driver.sendMessage({prompt:"Return the synthetic fixture response.",
  model:"gpt-6-2-thinking",reasoning_effort:"max",lane_id:"projection-lane",
  owner_receipt_nonce:"projection-nonce",push_events:true,wait_ms:0});
const events = publicEvents();
process.stdout.write(JSON.stringify({expected,initial,settled,events,events_before_completion:eventsBeforeCompletion,
  starts:env.startCalls.length,stops:env.stopCalls.length,cancels:env.cancelCalls.length}));

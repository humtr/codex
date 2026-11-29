import assert from 'node:assert/strict';
import { createHash, webcrypto } from 'node:crypto';
import fs from 'node:fs';
import vm from 'node:vm';

const sourcePath = process.argv[2];
if (!sourcePath) throw new Error('usage: node hidden-user-probe.mjs /absolute/path/page_driver.js');
const source = fs.readFileSync(sourcePath, 'utf8');
const hash = createHash('sha256').update(source).digest('hex');
const calls = [];
const markers = {
  visibleUser: 'SYNTHETIC_VISIBLE_USER',
  hiddenUser: 'SYNTHETIC_HIDDEN_USER_NOT_PUBLIC',
  hiddenAssistant: 'SYNTHETIC_HIDDEN_ASSISTANT_NOT_PUBLIC',
  rawCotAssistant: 'SYNTHETIC_RAW_COT_NOT_PUBLIC',
  visibleAssistant: 'SYNTHETIC_VISIBLE_ASSISTANT',
};
const message = (id, role, text, metadata = {}) => ({
  id, author: { role }, recipient: 'all',
  content: { content_type: 'text', parts: [text] }, metadata,
});
const conversation = {
  conversation_id: 'synthetic-projection-probe', title: 'Synthetic projection probe',
  current_node: 'n5', gizmo_id: null,
  mapping: {
    n1: { parent: null, message: message('m1', 'user', markers.visibleUser) },
    n2: { parent: 'n1', message: message('m2', 'user', markers.hiddenUser, { is_visually_hidden_from_conversation: true }) },
    n3: { parent: 'n2', message: message('m3', 'assistant', markers.hiddenAssistant, { is_visually_hidden_from_conversation: true }) },
    n4: { parent: 'n3', message: message('m4', 'assistant', markers.rawCotAssistant, { summary_type: 'raw_cot' }) },
    n5: { parent: 'n4', message: message('m5', 'assistant', markers.visibleAssistant) },
  },
};
const sandbox = {
  location: new URL('https://chatgpt.com/c/synthetic-projection-probe'),
  window: { location: new URL('https://chatgpt.com/c/synthetic-projection-probe') },
  document: { querySelector: () => null, querySelectorAll: () => [], getElementById: () => null },
  crypto: webcrypto,
  fetch: async (url, options = {}) => {
    const method = options.method || 'GET';
    calls.push({ method, url });
    assert.equal(method, 'GET', 'probe must never attempt a write');
    let body;
    if (url === '/backend-api/me') body = { id: 'synthetic-user', account_id: 'synthetic-account' };
    else if (url === '/backend-api/conversation/synthetic-projection-probe') body = conversation;
    else throw new Error('unexpected synthetic request: ' + url);
    return { ok: true, status: 200, text: async () => JSON.stringify(body) };
  },
  setTimeout, clearTimeout, AbortController, Intl, URL, Date, TextEncoder,
};
sandbox.globalThis = sandbox;
vm.runInNewContext(source, sandbox, { filename: sourcePath });
const result = await sandbox.__termuxChatGptDriver.readChat({
  chat_id: 'synthetic-projection-probe',
  expected_account_id: 'synthetic-account', expected_user_id: 'synthetic-user',
});
assert.equal(result.state, 'ok');
assert.equal(result.identity_verified, true);
const serialized = JSON.stringify(result);
const exposed = Object.fromEntries(Object.entries(markers).map(([key, value]) => [key, serialized.includes(value)]));
assert.equal(exposed.visibleUser, true, 'visible user positive control');
assert.equal(exposed.visibleAssistant, true, 'visible assistant positive control');
assert.equal(exposed.hiddenAssistant, false, 'hidden assistant negative control');
assert.equal(exposed.rawCotAssistant, false, 'raw-cot assistant negative control');
const violated = exposed.hiddenUser !== false;
console.log(JSON.stringify({
  probe: 'synthetic pinned readChat public projection',
  node: process.version, source_path: sourcePath, source_sha256: hash,
  source_unmodified_sha256: createHash('sha256').update(fs.readFileSync(sourcePath)).digest('hex'),
  fixture: 'only synthetic strings; all fetches mocked; no completion client or real network',
  result_state: result.state, identity_verified: result.identity_verified,
  observed_message_ids: Array.from(result.messages, x => x.id),
  observed_user_turn_count: result.user_turn_count,
  expected_message_ids: ['m1', 'm5'], expected_user_turn_count: 1,
  marker_exposure: exposed, hidden_user_public_projection_violation: violated,
  mock_calls: calls,
}, null, 2));
process.exitCode = violated ? 1 : 0;

// Test-only concrete CDP envelopes. Rust tests supply explicit acceptance oracles.
// No browser or network access; use the same JSON.stringify and NUL framing as CDP.
import fs from "node:fs";
const spec = JSON.parse(process.argv[2]);
const event = spec.event;
if (spec.raw_bytes !== undefined) {
  const unit = spec.unit ?? "x";
  const n = Buffer.byteLength(unit);
  event.text = unit.repeat(Math.floor(spec.raw_bytes / n)) + "x".repeat(spec.raw_bytes % n);
  if (Buffer.byteLength(event.text) !== spec.raw_bytes) throw Error("raw bytes");
}
if (spec.text_to_payload !== undefined) {
  event.text = "";
  event.text = "x".repeat(spec.text_to_payload - Buffer.byteLength(JSON.stringify(event)));
  if (Buffer.byteLength(JSON.stringify(event)) !== spec.text_to_payload) throw Error("text payload");
}
if (spec.payload_bytes !== undefined) {
  event.padding = "";
  event.padding = "p".repeat(spec.payload_bytes - Buffer.byteLength(JSON.stringify(event)));
  if (Buffer.byteLength(JSON.stringify(event)) !== spec.payload_bytes) throw Error("payload");
}
const payload = spec.malformed ?? JSON.stringify(event);
const outer = {
  method: "Runtime.bindingCalled",
  sessionId: spec.session === null ? undefined : spec.session ?? "session",
  params: {name: spec.binding ?? "__termuxChatGptStream", payload},
};
if (spec.frame_bytes !== undefined) {
  outer.padding = "";
  outer.padding = "p".repeat(spec.frame_bytes - 1 - Buffer.byteLength(JSON.stringify(outer)));
}
const frame = Buffer.from(JSON.stringify(outer) + "\0");
if (spec.frame_bytes !== undefined && frame.length !== spec.frame_bytes) throw Error("frame");
const meta = {payload: Buffer.byteLength(payload), frame: frame.length,
  raw: typeof event.text === "string" ? Buffer.byteLength(event.text) : null};
fs.writeFileSync(1, JSON.stringify(meta) + "\n");
fs.writeFileSync(1, frame);

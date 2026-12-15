// Optional integration test: ffmpeg with flite, faster-whisper and a cached tiny model.
import { Detector, Resample } from "../src/wake.ts";
import { localASR, agentClient } from "./voice.mjs";
import { start } from "./server.mjs";
import { execFileSync } from "node:child_process";
import { WebSocket } from "ws";
import { once } from "node:events";
import http from "node:http";
import assert from "node:assert/strict";
const synth = (s, speed = 1) =>
  execFileSync("ffmpeg", [
    "-loglevel",
    "error",
    "-f",
    "lavfi",
    "-i",
    "flite=text=" + s + ":voice=slt",
    "-af",
    "atempo=" + speed + ",apad=pad_dur=1",
    "-ar",
    "48000",
    "-ac",
    "2",
    "-f",
    "s16le",
    "pipe:1",
  ]);
let clip;
const d = new Detector(
    () => {},
    (a) => {
      assert.ok(!clip);
      clip = a;
    },
  ),
  rs = new Resample();
function say(text, speed = 1) {
  const x = synth(text, speed);
  for (let i = 0; i < x.length; i += 2048)
    rs.feed(x.subarray(i, i + 2048), 48000, 2, (f) => d.feed(f));
}
for (const s of [1, 0.94, 1.1]) say("hello luna", s);
assert.equal(d.mode, "listen");
for (const t of [
  "what time is it",
  "thank you",
  "good morning",
  "goodbye",
  "turn on the light",
  "how are you",
]) {
  say(t, 1.03);
  assert.equal(d.mode, "listen", t);
}
say("hello luna", 1.03);
assert.equal(d.mode, "command");
assert.equal(clip, undefined);
say("what is the weather like today");
assert.ok(clip);
assert.equal(d.mode, "busy");
console.log("wake, nonmatches and endpoint passed", clip.length);
if (!process.argv.includes("--asr")) process.exit(0);
process.env.WHISPER_MODEL ||= "tiny";
process.env.WHISPER_LANG = "en";
const worker = await localASR();
const target = http.createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  res.end(JSON.stringify({ reply: "echo " + JSON.parse(body).text }));
});
await new Promise((r) => target.listen(0, "127.0.0.1", r));
const g = await start("127.0.0.1", 0, 0, {
  ...worker,
  ask: agentClient({ AGENT_URL: "http://127.0.0.1:" + target.address().port }),
});
try {
  const ws = new WebSocket(g.pair.url, { ca: g.cert });
  await once(ws, "open");
  const answer = new Promise((ok, no) => {
    const timer = setTimeout(() => no(Error("timeout")), 30000);
    ws.on("message", (buf) => {
      const x = JSON.parse(buf);
      if (x.type === "voice.reply" || x.type === "voice.error") {
        clearTimeout(timer);
        ok(x);
      }
    });
  });
  ws.send(JSON.stringify({ type: "hello", token: g.pair.token }));
  ws.send(
    JSON.stringify({ type: "voice.begin", id: "v1", bytes: clip.length }),
  );
  for (let p = 0; p < clip.length; p += 4096) ws.send(clip.slice(p, p + 4096));
  ws.send(JSON.stringify({ type: "voice.end", id: "v1" }));
  const a = await answer;
  console.log(a);
  assert.match(a.reply, /weather/i);
} finally {
  target.close();
  g.close();
}

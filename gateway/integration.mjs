// Local-only integration smoke test. Keep 8769 free before running.
import { start } from "./server.mjs";
import { WebSocket } from "ws";
import { once } from "node:events";
import { spawn } from "node:child_process";
import assert from "node:assert/strict";
import http from "node:http";
const g = await start("127.0.0.1", 0, 8769);
const model = http.createServer((req, res) => {
  req.resume();
  res.end(
    JSON.stringify({
      choices: [
        {
          message: {
            content: JSON.stringify({
              title: "示例",
              id: "sample",
              blocks: [{ kind: "text", bind: "x" }],
              data: { x: "Hello" },
            }),
          },
        },
      ],
    }),
  );
});
await new Promise((resolve) => model.listen(0, "127.0.0.1", resolve));
const run = (...args) =>
  spawn("python3", ["gateway/client.py", ...args], {
    env: {
      ...process.env,
      OPENRAYNEO_KEY: g.secret,
      MODEL_URL: "http://127.0.0.1:" + model.address().port,
      MODEL_NAME: "mock",
    },
    stdio: ["ignore", "pipe", "inherit"],
  });
const ws = new WebSocket(g.pair.url, { ca: g.cert });
let child;
try {
  const gen = run("generate", "test");
  let body = "";
  gen.stdout.on("data", (chunk) => (body += chunk));
  assert.equal((await once(gen, "exit"))[0], 0);
  assert.equal(JSON.parse(body).actions[0].id, "ok");
  if (ws.readyState !== 1) await once(ws, "open");
  const steps = [];
  let opened = false;
  ws.on("message", (raw) => {
    const msg = JSON.parse(raw);
    const act = (action) =>
      ws.send(
        JSON.stringify({
          type: "ui.action",
          action,
          id: msg.id,
          rev: msg.rev,
          eventId: "test" + msg.rev,
        }),
      );
    if (msg.type === "ui.state" && !opened) {
      opened = true;
      steps.push("progress");
      act("detail");
    }
    if (msg.type === "ui.mount" && msg.id === "detail") {
      steps.push("detail");
      act("later");
    }
    if (msg.type === "ui.unmount") steps.push("closed");
  });
  ws.send(JSON.stringify({ type: "hello", token: g.pair.token }));
  child = run();
  const timeout = setTimeout(() => child.kill(), 9000);
  const [code] = await once(child, "exit");
  clearTimeout(timeout);
  assert.equal(code, 0);
  assert.deepEqual(steps, ["progress", "detail", "closed"]);
  console.log("Python demo + model stub + local WSS passed");
} finally {
  child?.kill();
  ws.close();
  model.close();
  g.close();
}

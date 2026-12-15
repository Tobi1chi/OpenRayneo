import test from "node:test";
import assert from "node:assert/strict";
import { WebSocket } from "ws";
import { once } from "node:events";
import { example, mount, update, bars } from "../src/protocol.ts";
import { start } from "./server.mjs";
test("DSL validation and state", () => {
  for (const i of [0, 1, 2, 3])
    assert.deepEqual(mount({ type: "ui.mount", ...example(i) }), example(i));
  const c = example(0),
    patch = { type: "ui.state", id: c.id, rev: 0, seq: 1, data: { pct: 23 } };
  assert.equal(update(c, patch).data.pct, 23);
  for (const p of [
    { seq: 0 },
    { rev: 3 },
    { data: { exec: "bad" } },
    { data: { pct: 101 } },
  ])
    assert.throws(() => update(c, { ...patch, ...p }));
  assert.throws(() =>
    mount({ ...c, type: "ui.mount", blocks: [{ kind: "eval", bind: "pct" }] }),
  );
  assert.equal(bars([1, 2, 3]), "▁▅█");
});
test(
  "HTTPS pairing, HTTP control, replay, reconnect and unmount",
  { timeout: 10000 },
  async (t) => {
    const g = await start("127.0.0.1", 0, 0);
    t.after(() => g.close());
    const req = (path, x) =>
      fetch(g.endpoint + path, {
        headers: { Authorization: "Bearer " + g.secret },
        method: x ? "POST" : "GET",
        body: JSON.stringify(x),
      });
    assert.equal((await fetch(g.endpoint + "/status")).status, 401);
    const dial = async () => {
      const ws = new WebSocket(g.pair.url, { ca: g.cert });
      await once(ws, "open");
      assert.equal(
        ws._socket
          .getPeerCertificate()
          .fingerprint256.replaceAll(":", "")
          .toLowerCase(),
        g.pair.fp,
      );
      return ws;
    };
    const bad = await dial();
    bad.send("{}");
    assert.equal((await once(bad, "close"))[0], 1008);
    async function connect() {
      const ws = await dial(),
        inbox = [],
        queue = [];
      ws.on("message", (m) => {
        const data = JSON.parse(m);
        if (queue.length) queue.shift()(data);
        else inbox.push(data);
      });
      ws.send(JSON.stringify({ type: "hello", token: g.pair.token }));
      const next = () =>
        inbox.length
          ? Promise.resolve(inbox.shift())
          : new Promise((r) => queue.push(r));
      assert.equal((await next()).type, "ready");
      return { ws, next };
    }
    const { ws, next } = await connect();
    const { rev } = await (
      await req("/ui", { ...example(0), type: "ui.mount", id: "work" })
    ).json();
    assert.equal((await next()).rev, rev);
    const patch = {
      type: "ui.state",
      id: "work",
      rev,
      seq: 1,
      data: { pct: 82 },
    };
    assert.equal((await req("/ui", patch)).status, 200);
    assert.equal((await next()).data.pct, 82);
    assert.equal((await req("/ui", patch)).status, 400);
    for (const action of ["bad", "try", "try"]) {
      ws.send(
        JSON.stringify({
          type: "ui.action",
          eventId: "ev1",
          rev,
          id: "work",
          action,
        }),
      );
      assert.equal((await next()).ok, action === "try");
    }
    assert.equal((await (await req("/events")).json()).length, 1);
    ws.close();
    const b = await connect();
    assert.equal((await b.next()).data.pct, 82);
    await req("/ui", { type: "ui.unmount", rev, id: "work" });
    assert.equal((await b.next()).type, "ui.unmount");
  },
);
import { plot, pages } from "../src/charts.ts";
test("grid, page packing, update offscreen, max size", () => {
  const d = example(3);
  assert.deepEqual(
    pages(d.blocks).map((p) => p.map((r) => r.length)),
    [
      [2, 2],
      [2, 2],
    ],
  );
  assert.equal(
    update(d, { type: "ui.state", id: d.id, rev: 3, seq: 1, data: { run: 1 } })
      .data.run,
    1,
  );
  for (const bad of [
    { load: 120 },
    { power: [-1, 7] },
    { temp: Array(49).fill(1) },
  ])
    assert.throws(() =>
      update(d, { type: "ui.state", id: d.id, rev: 3, seq: 1, data: bad }),
    );
  for (let n = 1; n <= 12; n++)
    for (let mask = 0; mask < 2 ** n; mask++) {
      const b = Array.from({ length: n }, (_, i) => ({
        kind: mask & (1 << i) ? "text" : "metric",
        bind: "m" + i,
      }));
      const arr = pages(b);
      assert.deepEqual(arr.flat(2), b);
      assert.ok(
        arr.every(
          (p) =>
            p.length <= 2 &&
            p.every(
              (r) =>
                r.length === 1 ||
                (r.length === 2 && r.every((v) => v.kind !== "text")),
            ),
        ),
      );
    }
  assert.throws(() =>
    mount({ ...d, type: "ui.mount", blocks: Array(13).fill(d.blocks[0]) }),
  );
});
test("charts remain inside their bounds including zero and flat cases", () => {
  let count = 0;
  function point(x, y) {
    count++;
    assert.ok(x >= 0 && x <= 108 && y >= 0 && y <= 48);
  }
  const canvas = {
    drawLine(_, x, y, a, b) {
      point(x, y);
      point(a, b);
    },
    drawCircle(_, x, y, r) {
      point(x - r, y - r);
      point(x + r, y + r);
    },
    drawRect(_, x, y, w, h) {
      point(x, y);
      point(x + w, y + h);
    },
  };
  for (const a of [
    [0, 0],
    [0, 100],
    [10, 90, 50],
  ])
    for (const k of ["gauge", "progress", "histogram", "sparkline"])
      plot(canvas, 0, 0, k, a);
  assert.ok(count > 100);
});
import { listen } from "../openpa/bridge.mjs";
import { channel, agentClient } from "./voice.mjs";
import { Detector, Resample } from "../src/wake.ts";
test("local adapter uses matching DSH task only and requires bearer", async (t) => {
  const key = "a".repeat(48);
  let disposed = 0;
  const s = await listen(
    { get: () => new Map([["pa-main", {}]]) },
    () => ({
      start: async (task, sink) => {
        sink.update({ taskId: "old", revision: 1, text: "stale" });
        sink.update({ taskId: task.id, revision: task.revision, text: "ok" });
        return { accepted: true };
      },
      dispose: () => disposed++,
    }),
    key,
    0,
  );
  t.after(() => s.close());
  const opt = {
    AGENT_URL: "http://127.0.0.1:" + s.address().port + "/voice",
    AGENT_KEY: key,
  };
  await assert.rejects(agentClient({ ...opt, AGENT_KEY: "wrong" })("hello"));
  assert.equal(await agentClient(opt)("hello"), "ok");
  assert.equal(disposed, 1);
});
test("voice rejects unsolicited bytes, cancels stale transcription before Agent", async () => {
  let release,
    calls = 0;
  const ch = channel(
    {
      transcribe: () => new Promise((r) => (release = r)),
      ask: async () => {
        calls++;
      },
    },
    () => {},
  );
  assert.throws(() => ch.handle(Buffer.alloc(6400)));
  assert.throws(() =>
    ch.handle({ type: "voice.begin", id: "v1", bytes: 480002 }),
  );
  ch.handle({ type: "voice.begin", id: "v2", bytes: 6400 });
  ch.handle(Buffer.alloc(6400));
  ch.handle({ type: "voice.end", id: "v2" });
  ch.stop();
  release("ignore me");
  await new Promise((r) => setImmediate(r));
  assert.equal(calls, 0);
});
test("silent command times out without upload, resample supported rates", () => {
  let d = new Detector(
    () => {},
    () => assert.fail("unexpected upload"),
  );
  d.refs = [[], [], []];
  d.command();
  for (let k = 0; k < 301; k++) d.feed(new Int16Array(320));
  assert.equal(d.mode, "listen");
  for (const sr of [8000, 16000, 22050, 44100, 48000]) {
    let frames = 0;
    new Resample().feed(new Uint8Array(sr * 4), sr, 2, () => frames++);
    assert.equal(frames, 50);
  }
});

// Optional Cordis plugin for pa-voice's existing DSH session delegator.
// Does not take over paAgentmsg's global recipient.
import http from "node:http";
import { pathToFileURL } from "node:url";
import { resolve } from "node:path";
import { randomUUID } from "node:crypto";
export const name = "openrayneo-pa-bridge";
export const inject = [];
export async function listen(ctx, createSessionDelegator, key, port = 8771) {
  if (!key || key.length < 32)
    throw Error("Set OPENRAYNEO_PA_KEY to a random secret of 32+ characters");
  let busy = false;
  const server = http.createServer(async (req, res) => {
    const done = (n, reply) => {
      if (!res.destroyed)
        res
          .writeHead(n, {
            "Content-Type": "application/json",
            "Cache-Control": "no-store",
          })
          .end(JSON.stringify({ reply }));
    };
    if (req.method !== "POST" || req.url !== "/voice") return done(404, "");
    if (req.headers.authorization !== "Bearer " + key) return done(401, "");
    if (busy) return done(409, "");
    busy = true;
    let delegator, timeout;
    try {
      let raw = "";
      req.setEncoding("utf8");
      for await (const part of req) {
        raw += part;
        if (raw.length > 8192) return done(413, "");
      }
      const { text } = JSON.parse(raw);
      if (typeof text !== "string" || !text.trim() || text.length > 2000)
        return done(400, "");
      const agent = ctx
        .get("agents")
        ?.get(process.env.OPENRAYNEO_SESSION || "pa-main");
      if (!agent) return done(200, "主会话尚未启动，请先打开 OpenPA。");
      delegator = createSessionDelegator({ ctx, agent: () => agent });
      const id = "rayneo-" + randomUUID();
      const answer = await new Promise((resolve, reject) => {
        timeout = setTimeout(
          () => resolve("等待超时，任务可能仍在运行。"),
          65000,
        );
        res.on("close", () => resolve(""));
        const task = {
          id,
          revision: 1,
          conversationId: "openrayneo",
          at: new Date().toISOString(),
          context: [],
          request:
            "[眼镜语音转写，可能误识别。请直接简短文字回复，勿用 im_send。涉及外发、删除、支付或审批请转到主界面人工确认。] " +
            text,
        };
        Promise.resolve(
          delegator.start(task, {
            update: (e) => {
              if (e.taskId === id && e.revision === 1) resolve(e.text);
            },
          }),
        ).then((r) => {
          if (!r.accepted) resolve(r.detail || "主会话没有接收请求");
        }, reject);
      });
      done(200, answer);
    } catch {
      done(500, "");
    } finally {
      clearTimeout(timeout);
      busy = false;
      await delegator?.dispose();
    }
  });
  server.requestTimeout = 10000;
  await new Promise((ok, no) =>
    server.once("error", no).listen(port, "127.0.0.1", ok),
  );
  return server;
}
export function apply(ctx) {
  ctx.effect(async () => {
    const root = process.env.PA_VOICE_DIR;
    if (!root) throw Error("Set PA_VOICE_DIR to your local pa-voice checkout");
    const { createSessionDelegator } = await import(
      pathToFileURL(resolve(root, "packages/dsh/src/session-delegator.ts")).href
    );
    const server = await listen(
      ctx,
      createSessionDelegator,
      process.env.OPENRAYNEO_PA_KEY,
    );
    return () => {
      server.close();
      server.closeAllConnections();
    };
  });
}

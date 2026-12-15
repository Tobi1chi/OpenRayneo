import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { randomUUID } from "node:crypto";

export async function localASR() {
  const p = spawn(
    process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
    [fileURLToPath(new URL("./asr.py", import.meta.url))],
    { stdio: ["pipe", "pipe", "inherit"] },
  );
  const lines = createInterface({ input: p.stdout })[Symbol.asyncIterator]();
  let busy = false;
  const read = async () => {
    for (;;) {
      const x = await lines.next();
      if (x.done) throw Error("ASR stopped");
      if (x.value.startsWith("{")) return JSON.parse(x.value);
    }
  };
  p.stdin.on("error", () => {});
  p.on("error", () => console.error("无法启动 Python，请设置 PYTHON"));
  try {
    if (!(await read()).ready) throw Error("ASR not ready");
  } catch (e) {
    p.kill();
    throw e;
  }
  return {
    close: () => p.kill(),
    async transcribe(audio) {
      if (busy || p.exitCode !== null) throw Error("ASR unavailable");
      busy = true;
      try {
        const len = Buffer.alloc(4);
        len.writeUInt32LE(audio.length);
        p.stdin.write(Buffer.concat([len, audio]));
        const x = await read();
        if (x.error) throw Error("ASR failed");
        return x.text;
      } finally {
        busy = false;
      }
    },
  };
}
export function agentClient(env = process.env) {
  const hook = env.AGENT_URL,
    url = hook || env.MODEL_URL;
  if (!url) throw Error("请设置 AGENT_URL 或 MODEL_URL");
  const u = new URL(url);
  if (
    u.protocol !== "https:" &&
    !(
      u.protocol === "http:" &&
      ["127.0.0.1", "localhost", "[::1]"].includes(u.hostname)
    )
  )
    throw Error("远程端点须使用 HTTPS");
  if (!hook && !env.MODEL_NAME) throw Error("请设置 MODEL_NAME");
  const key = hook ? env.AGENT_KEY : env.MODEL_KEY;
  return async (text, session, history, signal) => {
    const request = hook
      ? { text, session_id: session, request_id: randomUUID() }
      : {
          model: env.MODEL_NAME,
          stream: false,
          messages: [
            {
              role: "system",
              content:
                "你是眼镜上的语音助手。简短回答，尽量不超过80字，不使用 Markdown。",
            },
            ...history,
            { role: "user", content: text },
          ],
        };
    const r = await fetch(u, {
      method: "POST",
      signal,
      redirect: "error",
      headers: {
        "Content-Type": "application/json",
        ...(key ? { Authorization: "Bearer " + key } : {}),
      },
      body: JSON.stringify(request),
    });
    if (!r.ok) throw Error("agent HTTP " + r.status);
    const x = await r.json(),
      answer = hook ? (x.reply ?? x.text) : x.choices?.[0]?.message?.content;
    if (typeof answer !== "string" || !answer.trim()) throw Error("no answer");
    return answer.trim().slice(0, 600);
  };
}
export async function setupVoice() {
  const ask = agentClient();
  console.log("加载本地 Whisper 模型…");
  const worker = await localASR();
  return { ...worker, ask };
}
export function channel(service, send) {
  const session = randomUUID(),
    history = [];
  let input, job, expiry;
  function stop() {
    clearTimeout(expiry);
    input = null;
    job?.abort();
    job = null;
  }
  function reject(id, msg) {
    stop();
    send({ type: "voice.error", id, message: msg });
  }
  async function finish({ id, parts }) {
    const ctrl = new AbortController();
    job = ctrl;
    expiry = setTimeout(() => {
      if (job === ctrl) reject(id, "响应超时");
    }, 85000);
    let stage = "转写失败";
    try {
      const text = await service.transcribe(Buffer.concat(parts));
      if (job !== ctrl) return;
      if (!text) return reject(id, "未听清，请重试");
      send({ type: "voice.text", id, text: text.slice(0, 300) });
      stage = "Agent 请求失败";
      const reply = await service.ask(text, session, history, ctrl.signal);
      if (job !== ctrl) return;
      history.push(
        { role: "user", content: text },
        { role: "assistant", content: reply },
      );
      if (history.length > 12) history.splice(0, 2);
      stop();
      send({ type: "voice.reply", id, reply });
    } catch {
      if (job === ctrl) reject(id, stage);
    }
  }
  return {
    stop,
    handle(x) {
      if (!service) throw Error("voice disabled");
      if (Buffer.isBuffer(x)) {
        if (
          !input ||
          !x.length ||
          x.length % 2 ||
          input.size + x.length > input.bytes
        )
          throw Error("frame");
        input.parts.push(x);
        input.size += x.length;
        return;
      }
      if (x.type === "voice.cancel") {
        stop();
        return;
      }
      if (
        x.type === "voice.begin" &&
        !input &&
        !job &&
        typeof x.id === "string" &&
        /^v[0-9_]{1,42}$/.test(x.id) &&
        Number.isInteger(x.bytes) &&
        x.bytes >= 6400 &&
        x.bytes <= 480000 &&
        x.bytes % 2 === 0
      ) {
        input = { id: x.id, bytes: x.bytes, size: 0, parts: [] };
        expiry = setTimeout(() => reject(x.id, "上传超时"), 15000);
        return;
      }
      if (
        x.type === "voice.end" &&
        input &&
        x.id === input.id &&
        input.bytes === input.size
      ) {
        const c = input;
        input = null;
        clearTimeout(expiry);
        void finish(c);
        return;
      }
      throw Error("voice protocol");
    },
  };
}

import {
  audioCapture,
  appContext,
  state,
  WebSocketClient, scanner,
  timers,
} from "rapp";
import { Detector, Resample } from "./wake";
export const micStatus = state(""),
  micDetail = state("配对语音网关后，录三遍同一短语。"),
  micLabel = state("开启唤醒监听");
let enabled = false,
  version = 0,
  engine: Detector | undefined,
  peer: WebSocketClient | undefined,
  request = "",
  cleanup: (() => void)[] = [],
  timer: ReturnType<typeof timers.setTimeout> | undefined;
let closing = Promise.resolve();
export function configureVoice(available: boolean) {
  enabled = available;
  micDetail.set(
    available
      ? "已就绪 · 只上传唤醒后的一句话"
      : "语音未启用 · 电脑运行 npm run voice",
  );
}
export function endMic(why = "监听已关闭") {
  version++;
  if (timer) timers.clearTimeout(timer);
  if (peer && request)
    void peer.send(JSON.stringify({ type: "voice.cancel" })).catch(() => {});
  request = "";
  peer = undefined;
  const live = !!engine;
  engine = undefined;
  for (const off of cleanup.splice(0)) off();
  if (live)
    closing = closing.then(async () => {
      try {
        await audioCapture.stopStream();
      } catch {}
    });
  micStatus.set("");
  micDetail.set(why);
  micLabel.set("开启唤醒监听");
}
function settle() {
  if (timer) timers.clearTimeout(timer);
  request = "";
  engine?.reset();
}
export function receiveVoice(
  x: {
    id: string;
    type: string;
    text?: string;
    reply?: string;
    message?: string;
  },
  reply: (s: string) => void,
) {
  if (!engine || !request || x.id !== request) return;
  if (x.type === "voice.text") {
    micStatus.set("思考中");
    micDetail.set("识别：" + x.text);
    return;
  }
  if (x.type === "voice.reply" || x.type === "voice.error") {
    settle();
    if (x.reply) reply(x.reply);
    else {
      micDetail.set(x.message || "语音失败");
      reply(x.message || "语音失败，请重试");
    }
  }
}
let serial = 0;
async function submit(pcm: Uint8Array, v: number) {
  const client = peer;
  if (!client || v !== version) return;
  const id = "v" + Date.now() + "_" + ++serial;
  request = id;
  timer = timers.setTimeout(() => {
    if (id === request) endMic("等待超时 · 请重新开启");
  }, 105000);
  try {
    await client.send(
      JSON.stringify({ type: "voice.begin", id, bytes: pcm.byteLength }),
    );
    for (let offset = 0; offset < pcm.byteLength; offset += 4096) {
      if (v !== version || id !== request) return;
      await client.send(pcm.slice(offset, offset + 4096));
    }
    if (v === version && id === request)
      await client.send(JSON.stringify({ type: "voice.end", id }));
  } catch {
    if (v === version) endMic("语音上传失败");
  }
}
export function manual() {
  if (engine && engine.mode !== "busy" && peer) engine.command();
  else micDetail.set("先开启监听，等待上轮结束");
}
export function retrain() {
  if (!engine || engine.mode === "busy") return;
  engine.refs = [];
  engine.reset();
}
export async function toggleMic(client?: WebSocketClient) {
  if (engine) {
    endMic();
    return;
  }
  if (!enabled || !client) {
    micDetail.set("请先扫码连接语音网关");
    return;
  }
  if (!appContext.isSceneVisible("glasses")) {
    micDetail.set("请先打开眼镜显示页面");
    return;
  }
  const v = ++version;
  await closing;
  if (v !== version) return;
  peer = client;
  const d = new Detector(
    (s) => {
      if (v === version) {
        micStatus.set(s);
        micDetail.set(
          s +
            (s === "等待唤醒" ? " · 说唤醒词后停顿" : " · 请留停顿") +
            "\n" +
            source,
        );
      }
    },
    (a) => {
      void submit(a, v);
    },
  );
  engine = d;
  micLabel.set("关闭监听");
  micDetail.set("准备眼镜麦克风…");
  let source = "";
  try {
    const caps = await audioCapture.capabilities();
    if (v !== version) return;
    const list = (await audioCapture.sources()).filter(
      (s) => s.kind === "glasses",
    );
    if (v !== version) return;
    const mic = list.find((s) => s.channelId === "microphone.24h") ?? list[0];
    if (!mic) {
      endMic("没有可用眼镜麦克风");
      return;
    }
    source = mic.channelId + " " + mic.format + " " + mic.sampleRate + " Hz";
    if (
      !/pcm|s16|int16/i.test(mic.format) ||
      /float|f32|32bit|s32|24bit|s24|s16be|opus/i.test(mic.format)
    ) {
      endMic("不支持音频格式 " + source);
      return;
    }
    const convert = new Resample();
    const handle = (f: {
      sourceId: string;
      bytes: Uint8Array | number[];
      channels: number;
      sampleRate: number;
    }) => {
      if (v !== version || f.sourceId !== mic.sourceId) return;
      try {
        convert.feed(
          f.bytes instanceof Uint8Array ? f.bytes : Uint8Array.from(f.bytes),
          f.sampleRate,
          f.channels,
          (x) => {
            if (v === version) d.feed(x);
          },
        );
      } catch {
        endMic("无法解码 " + source);
      }
    };
    cleanup.push(
      caps.binaryFrames
        ? audioCapture.onBinaryData(handle)
        : audioCapture.onData(handle),
      audioCapture.onError((e) => {
        if (v === version) endMic("麦克风 " + e.code);
      }),
      audioCapture.onSourceChanged((e) => {
        if (v === version && e.stopped) endMic("音频已停止");
      }),
      appContext.onSceneVisibilityChanged((e) => {
        if (v === version && e.target === "glasses" && !e.visible)
          endMic("眼镜界面隐藏，已停听");
      }),
    );
    const started = audioCapture.startStream({
      sources: [mic],
      mode: "independent",
      onSourceLoss: "stopAll",
      delivery: caps.binaryFrames ? "binary" : "json",
    });
    closing = started.then(
      () => {},
      () => {},
    );
    const state = await started;
    if (v !== version) return;
    if (
      !state.streaming ||
      state.deliveryFailed ||
      !appContext.isSceneVisible("glasses")
    ) {
      endMic("麦克风启动失败");
      return;
    }
    d.reset();
  } catch (e) {
    if (v === version)
      endMic("麦克风不可用 " + source + " " + String(e).slice(0, 55));
  }
}

// Voice has its own authorization, endpoint and lifetime. A reply never replaces a display card.
export const voiceReady = state(false), voiceInfo = state("可独立连接语音服务");
let audioPeer: WebSocketClient | undefined;
let generation = 0;
export function disconnectAudio(message = "语音已断开") {
  generation++;
  endMic();
  const old = audioPeer;
  audioPeer = undefined;
  if (old) void old.close().catch(() => {});
  voiceReady.set(false);
  configureVoice(false);
  voiceInfo.set(message);
}
export function toggleAudio() {
  return toggleMic(voiceReady.get() ? audioPeer : undefined);
}
export async function pairAudio() {
  if (audioPeer) return;
  const id = ++generation;
  voiceInfo.set("请扫描语音服务配对码");
  try {
    const scan = await scanner.scan({formats:["qrCode"]});
    if(id !== generation) return;
    if(!scan) { voiceInfo.set("已取消语音配对"); return; }
    const p = JSON.parse(scan.text);
    if(!/^wss:\/\/(\d{1,3}\.){3}\d{1,3}:\d{1,5}\/voice$/.test(p.url) ||
       !/^[0-9a-f]{64}$/.test(p.fp) || !/^[0-9a-f]{48}$/.test(p.token)) throw Error("voice QR");
    const client = new WebSocketClient();
    audioPeer = client;
    voiceInfo.set("核对语音服务 " + p.url);
    const timeout = timers.setTimeout(() => {
      if (id === generation && !voiceReady.get()) disconnectAudio("语音连接超时");
    }, 30000);
    client.onClose(() => {
      timers.clearTimeout(timeout);
      if (id === generation) disconnectAudio();
    });
    client.onMessage(raw => {
      if(id!==generation || typeof raw!=="string" || raw.length>8192) return;
      let x;
      try { x=JSON.parse(raw); } catch { return; }
      if(x?.type==="ready" && x.voice===true){
        timers.clearTimeout(timeout);
        configureVoice(true);
        voiceReady.set(true);
        voiceInfo.set("语音已连接");
      } else if(voiceReady.get() && typeof x?.type==="string"){
        receiveVoice(x, text=>voiceInfo.set(text));
      }
    });
    await client.connect({url:p.url,certificateSha256:p.fp,connectTimeoutMs:10000});
    if(id!==generation) { void client.close().catch(()=>{}); return; }
    await client.send(JSON.stringify({type:"hello",token:p.token}));
  } catch {
    if(id===generation) disconnectAudio("语音配对失败，请重新扫码");
  }
}

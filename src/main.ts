import {
  timers,
  appContext,
  Custom,
  State,
  KeyEvent,
  type InputEvent,
  Column,
  Row,
  Text,
  Space,
  ForEach,
  UIScene,
  state,
  scanner,
  WebSocketClient,
  webSocketTrust,
  type UI,
} from "rapp";
import {
  Templates,
  mount,
  update,
  click,
  type Card,
  type Block,
  type Action,
} from "./protocol";

import type { MotionLayer } from "./layout";
import { Surface } from "./surface";
import { PhonePage } from "./phone";
import { pages, plot } from "./charts";

export type { Line, Frame, Choice };

@State
class Drawing {
  samples: number[] = [];
}
class Line {
  readonly percent = state(0);
  readonly text = state("");
  readonly charts: number[];
  readonly graph = state(new Drawing());
  readonly kind: string;
  readonly label: string;
  readonly bind: string;
  constructor(b: Block) {
    this.charts = b.kind === "metric" ? [] : [1];
    this.kind = b.kind;
    this.label =
      b.label ||
      (b.kind === "progress"
        ? "进度"
        : b.kind === "sparkline"
          ? "趋势"
          : b.kind === "histogram"
            ? "分布"
            : "负载");
    this.bind = b.bind;
  }
  paint(c: Card) {
    const v = c.data[this.bind];
    if (this.kind === "text" || this.kind === "metric") {
      this.text.set(String(v));
      return;
    }
    if (typeof v === "number") this.percent.set(v);
    const a = Array.isArray(v) ? v : [Number(v)];
    this.text.set(
      String(Math.round(a[a.length - 1] * 100) / 100) +
        (Array.isArray(v) ? "" : "%"),
    );
    this.graph.update((d) => {
        d.samples = a.slice();
      });
  }
}
@State
class Frame { json = ""; }
const scene = state(new Frame());
const layers = state<MotionLayer>([]);
let templates = new Templates();
type Choice = Action & { epoch: number; turn?: boolean };
const lines = state<Line[]>([]),
  buttons = state<Choice>([]),
  title = state("RayneoGenUI"),
  status = state(""),
  info = state("让手机和电脑连接同一局域网，扫描电脑上的配对码。");
let current: Card | undefined,
  epoch = 0,
  session = 0,
  serial = 0,
  pending = "",
  online = false;
let page = 0;
const indicator = state(""),
  connected = state(false),

  source = state("");
let socket: WebSocketClient | undefined;

let ackTimer: ReturnType<typeof timers.setTimeout> | undefined;
function clearAction() {
  if (ackTimer !== undefined) timers.clearTimeout(ackTimer);
  ackTimer = undefined;
  pending = "";
}
function applied(c?: Card) {
  if (!online || !socket || !c) return;
  void socket.send(JSON.stringify({type:"ui.applied", id:c.id, rev:c.rev, seq:c.seq})).catch(()=>{});
}
function show(c?: Card) {
  page = 0;
  current = c;
  clearAction();
  connected.set(online);
  source.set(online ? "当前任务" : c ? "扫码卡片" : "");
  render();
  applied(c);
  status.set("");
}
function render() {
  const c = current;
  epoch++;
  title.set(c?.title ?? (online ? "等待 Agent 推送" : ""));
  layers.set((c?.layout?.layers ?? []).map((layer,index) => ({ ...layer, instance: epoch + ":" + index })));
  scene.update(frame => { frame.json = c?.layout ? JSON.stringify({layout:c.layout,data:c.data}) : ""; });
  const groups = c ? pages(c.blocks) : [];
  const rows = (groups[page] ?? []).map((row) => row.map((b) => new Line(b)));
  if (c) rows.forEach((row) => row.forEach((r) => r.paint(c)));
  lines.set(rows);
  indicator.set(groups.length > 1 ? page + 1 + " / " + groups.length : "");
  const options: Choice[] = c ? c.actions.map(a => ({ ...a, epoch })) : [];
  if (groups.length > 1) options.push({ turn:true, id:"", label:"翻页", epoch });
  buttons.set(options);
}
function patch(x: unknown) {
  if (!current) return;
  const c = update(current, x);
  current = c;
  if(c.layout){
    scene.update(frame => { frame.json = JSON.stringify({layout:c.layout,data:c.data}); });
    return;
  }
  lines.get().forEach((row) =>
    row.forEach((r) => {
      if (
        Object.prototype.hasOwnProperty.call(
          (x as { data: object }).data,
          r.bind,
        )
      )
        r.paint(c);
    }),
  );
}
function act(a: Choice) {
  const c = current;
  if (!c || a.epoch !== epoch) return;
  if (a.turn) {
    page = (page + 1) % pages(c.blocks).length;
    render();
    return;
  }
  if (pending) return;
  if (online) {
    const client = socket;
    if (!client) return;
    const eventId = "e" + Date.now() + "_" + ++serial;
    const event = click(c, {
      type: "ui.action",
      id: c.id,
      rev: c.rev,
      action: a.id,
      eventId,
    });
    pending = eventId;
    status.set("提交中");
    ackTimer = timers.setTimeout(() => {
      if (pending !== eventId) return;
      clearAction();
      status.set("结果未知");
    }, 5000);
    client.send(JSON.stringify(event)).catch(() => {
      if (pending !== eventId) return;
      clearAction();
      status.set("发送失败");
    });
    return;
  }
  status.set("选择 " + a.label);
}
function stop(msg: string) {

  templates = new Templates();
  session++;
  const old = socket;
  socket = undefined;
  online = false;

  if (old) void old.close().catch(() => {});
  info.set(msg);
  show();
}
async function pair() {
  stop("请扫描电脑上的配对码");
  const token = session;
  try {
    const scan = await scanner.scan({ formats: ["qrCode"] });
    if (session !== token) return;
    if (!scan) {
      info.set("已取消扫码");
      return;
    }
    const p = JSON.parse(scan.text);
    if (p.type === "ui.mount") {
      const c = mount({ ...p, rev: 0, seq: 0 });
      show(c);
      info.set("离线卡片 · 按钮仅本地回显");
      return;
    }
    if (
      !/^wss:\/\/([0-9]{1,3}\.){3}[0-9]{1,3}:7443\/ui$/.test(p.url) ||
      !/^[0-9a-f]{64}$/.test(p.fp) ||
      !/^[0-9a-f]{48}$/.test(p.token)
    )
      throw Error("QR");
    info.set("请核对授权地址 " + p.url);
    await webSocketTrust.authorize({ url: p.url, certificateSha256: p.fp });
    if (session !== token) return;
    const client = new WebSocketClient();
    socket = client;
    client.onClose(() => {
      if (session === token) stop("连接关闭 · 请重新扫码");
    });
    client.onMessage((msg) => {
      if (session !== token || typeof msg !== "string" || msg.length > 32768)
        return;
      try {
        const x = JSON.parse(msg);
        if (x.type === "ready") {
          online = true;
          show();
          info.set("已连接 " + p.url);
          return;
        }
        if (!online) return;
        if (x.type === "ui.define") {
          templates.define(x.layout);
          return;
        }
        if (x.type === "ui.mount" || x.type === "ui.present") {
          const next = x.type === "ui.present" ? templates.resolve(x) : mount(x);
          show(next);
          return;
        }
        if (x.type === "ui.state") { patch(x); applied(current); }
        if (
          x.type === "ui.unmount" &&
          current &&
          current.id === x.id &&
          current.rev === x.rev
        )
          show();
        if (x.type === "ui.ack" && pending && x.eventId === pending) {
          status.set(x.ok ? "网关已收" : "已拒绝");
          clearAction();
        }
      } catch {
        status.set("忽略无效消息");
      }
    });
    await client.connect({ url: p.url, connectTimeoutMs: 10000 });
    if (token !== session) return;
    await client.send(JSON.stringify({ type: "hello", wire: 2, token: p.token }));
  } catch (e) {
    if (token === session) stop("配对失败 · 请检查相机权限、连接授权和局域网后重扫");
  }
}
const ink = 0x44ff66;
function Chart(r: Line): UI {
  return Custom({
    bind: r.graph,
    draw: ({ context, canvas, rect }) => {
      if (!rect || !context.samples.length) return;
      plot(
        canvas,
        rect.x + (r.kind === "gauge" ? 26 : 0),
        rect.y + (r.kind === "gauge" ? 0 : 10),
        r.kind,
        context.samples,
      );
    },
  }).style({ width: r.kind === "metric" ? 1 : 108, height: 48 });
}
function disposeHUD() {
  clearAction();
  if (!socket && !online) { session++; return; }
  stop("眼镜界面已关闭");
}
const calibration = state("校准");
let calibrating = false;
let firstCode: number | undefined, counterclockwiseCode: number | undefined, clockwiseCode: number | undefined;
function calibrate() {
  firstCode = undefined;
  calibrating = !calibrating;
  calibration.set(calibrating ? "逆时针转一格" : counterclockwiseCode === undefined ? "校准" : "已校准");
}
class HUD extends UIScene {
  protected override onCreate(): void {
    this.container.registerSceneCleanup(disposeHUD);
  }
  protected override onInputEvent(event: InputEvent): void {
    if (!(event instanceof KeyEvent)) return;
    if (event.key && /^(enter|confirm|ok|select|back|escape|space|backspace|center|dpad_center)$/i.test(event.key)) return;
    if (calibrating) {
      if (event.repeat) return;
      if (firstCode === undefined) {
        firstCode = event.code;
        calibration.set("顺时针转一格");
      } else if (firstCode !== event.code) {
        counterclockwiseCode = firstCode;
        clockwiseCode = event.code;
        calibrating = false;
        calibration.set("已校准");
      }
      return;
    }
    const delta = counterclockwiseCode !== undefined
      ? event.code === counterclockwiseCode ? -1 : event.code === clockwiseCode ? 1 : 0
      : event.key === "ArrowLeft" || event.key === "Left" ? -1
      : event.key === "ArrowRight" || event.key === "Right" ? 1 : 0;
    if (!delta) return;
    if (online && socket) {
      void socket.send(JSON.stringify({type:"ui.turn",delta})).catch(() => status.set("切换失败"));
    } else if (current && page + delta >= 0 && page + delta < pages(current.blocks).length) {
      page += delta;
      render();
    }
  }
  protected override buildContent(): UI {
    return Column({ justify:"center", align:"center" }, [
      scene.get().json ? Surface(scene, layers, 220) : [
        Text({str:title,maxLines:1}).style({width:504,height:36,fontSize:22,textColor:ink}),
      Column({ justify: "center" }, [
        ForEach(lines, (row) => {
          Row({ align: "center" }, [
            ForEach(row, (r) => {
              if (r.kind === "text") {
                Text({ str: r.text, maxLines: 1 }).style({
                  width: 494,
                  height: 64,
                  fontSize: 22,
                  textColor: ink,
                });
              } else {
                Row({ align: "center" }, [
                  Column({ justify: "center" }, [
                    Text({ str: r.label, maxLines: 1 }).style({
                      width: r.kind === "metric" ? 225 : 125,
                      height: 26,
                      fontSize: 18,
                      textColor: ink, opacity: 0.4,
                    }),
                    Text({ str: r.text, maxLines: 1 }).style({
                      width: r.kind === "metric" ? 225 : 125,
                      height: 29,
                      fontSize: 22,
                      textColor: ink,
                    }),
                  ]).style({
                    width: r.kind === "metric" ? 230 : 128,
                    height: 66,
                  }),
                  ForEach(r.charts, (slot) => {
                    Chart(r);
                  }),
                ]).style({
                  width: 244,
                  height: 72,
                  padding: 1,

                });
                Space(6);
              }
            }),
          ]).style({ width: 500, height: 82 });
        }),
      ]).style({ width: 500, height: 164 }),
      ],
    ]).style({width:540,height:220,background:0x000000}).onDispose(disposeHUD);
  }
}
class Phone extends UIScene {
  protected override buildContent(): UI {
    return PhonePage({
      calibration, calibrate, choices: buttons, choose: act, feedback: status, scene, layers,
      connected, info, source, title, page: indicator, rows: lines,
      scan: () => { void pair(); },
      disconnect: () => stop("已断开连接，重新扫码即可配对。"),
    });
  }
}
export async function main() {
  show();
  await appContext.runScene(HUD, { on: "glasses" });
  await appContext.runScene(Phone, { on: "phone" });
}

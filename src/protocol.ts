import { validateLayout, validateData, type Layout } from "./layout.ts";
// Wire v1 + v2. All values are inert data. No HTML, code, URLs or tool names.
export type Value = number | string | number[];
export type Data = Record<string, Value>;
export type Block = {
  kind: "text" | "metric" | "progress" | "sparkline" | "gauge" | "histogram";
  bind: string;
  label: string;
};
export type Action = { id: string; label: string };
export type Card = {
  id: string;
  rev: number;
  title: string;
  layout?: Layout;
  blocks: Block[];
  actions: Action[];
  data: Data;
  seq: number;
};
export type Click = {
  type: "ui.action";
  id: string;
  rev: number;
  eventId: string;
  action: string;
};
function requireOk(v: unknown): asserts v {
  if (!v) throw Error("invalid ui.v1");
}
function obj(v: unknown): Record<string, unknown> {
  requireOk(v && typeof v === "object" && !Array.isArray(v));
  return v as Record<string, unknown>;
}
function line(x: unknown, n: number): string {
  requireOk(
    typeof x === "string" &&
      x.trim() &&
      x.length <= n &&
      !/[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/.test(x),
  );
  return x;
}
function key(x: unknown) {
  const s = line(x, 48);
  requireOk(/^[a-zA-Z][a-zA-Z0-9_-]*$/.test(s) && !(s in {}));
  return s;
}
function count(x: unknown) {
  requireOk(typeof x === "number" && Number.isSafeInteger(x) && x >= 0);
  return x;
}
function block(v: unknown): Block {
  const b = obj(v),
    kind = b.kind;
  requireOk(
    kind === "text" ||
      kind === "metric" ||
      kind === "progress" ||
      kind === "sparkline" ||
      kind === "gauge" ||
      kind === "histogram",
  );
  return {
    kind,
    bind: key(b.bind),
    label: kind === "metric" || b.label ? line(b.label, 10) : "",
  };
}
function value(b: Block, v: unknown): Value {
  if (b.kind === "progress" || b.kind === "gauge") {
    requireOk(typeof v === "number" && v >= 0 && v <= 100);
    return v;
  }
  if (b.kind === "sparkline" || b.kind === "histogram") {
    requireOk(
      Array.isArray(v) &&
        v.length >= 2 &&
        v.length <= (b.kind === "sparkline" ? 48 : 24) &&
        v.every(
          (x) =>
            Number.isFinite(x) &&
            Math.abs(x) <= 1e9 &&
            (b.kind !== "histogram" || x >= 0),
        ),
    );
    return v.slice();
  }
  if (b.kind === "metric" && typeof v === "number" && Number.isFinite(v))
    return v;
  return line(v, b.kind === "text" ? 22 : 11);
}
export function mount(input: unknown): Card {
  const x = obj(input),
    raw = obj(x.data);
  if (x.type === "ui.present") {
    const layout = validateLayout(x.layout as Layout);
    validateData(layout, raw as Data);
    return { id:key(x.id), title:line(x.title,48), rev:count(x.rev), seq:count(x.seq ?? 0),
      layout, blocks:[], actions:[], data:raw as Data };
  }
  requireOk(
    x.type === "ui.mount" &&
      Array.isArray(x.blocks) &&
      x.blocks.length >= 1 &&
      x.blocks.length <= 12,
  );
  requireOk(
    Array.isArray(x.actions) && x.actions.length <= 2,
  );
  const blocks = x.blocks.map(block),
    data: Data = {};
  for (const b of blocks) {
    requireOk(!(b.bind in data));
    data[b.bind] = value(b, raw[b.bind]);
  }
  const actions = x.actions.map((a: unknown) => {
    const y = obj(a);
    return { id: key(y.id), label: line(y.label, 8) };
  });
  requireOk(actions.length < 2 || actions[0].id !== actions[1].id);
  return {
    id: key(x.id),
    rev: count(x.rev),
    seq: count(x.seq ?? 0),
    title: line(x.title, 17),
    blocks,
    actions,
    data,
  };
}
export function update(c: Card, input: unknown): Card {
  const x = obj(input),
    p = obj(x.data);
  requireOk(
    x.type === "ui.state" &&
      x.id === c.id &&
      x.rev === c.rev &&
      count(x.seq) > c.seq,
  );
  if (c.layout) {
    const data = { ...c.data, ...p } as Data;
    validateData(c.layout, data);
    return { ...c, seq: count(x.seq), data };
  }
  const data = { ...c.data };
  for (const k of Object.keys(p)) {
    const b = c.blocks.find((b) => b.bind === k);
    requireOk(b);
    data[k] = value(b, p[k]);
  }
  return { ...c, seq: count(x.seq), data };
}
export function click(c: Card, input: unknown): Click {
  const x = obj(input);
  requireOk(
    x.type === "ui.action" &&
      x.id === c.id &&
      x.rev === c.rev &&
      c.actions.some((a) => a.id === x.action),
  );
  return {
    type: "ui.action",
    id: c.id,
    rev: c.rev,
    eventId: key(x.eventId),
    action: key(x.action),
  };
}
export function bars(a: number[]) {
  const lo = Math.min(...a),
    range = Math.max(...a) - lo;
  return a
    .map((v) => "▁▂▃▄▅▆▇█"[range ? Math.round(((v - lo) * 7) / range) : 3])
    .join("");
}
export function example(i: number): Card {
  if (i === 3)
    return mount({
      type: "ui.mount",
      id: "demo3",
      title: "GPU · RX 7800 XT",
      blocks: [
        { kind: "gauge", label: "核心负载", bind: "load" },
        { kind: "sparkline", label: "温度 °C", bind: "temp" },
        { kind: "progress", label: "显存占用", bind: "mem" },
        { kind: "histogram", label: "功耗 W", bind: "power" },
        { kind: "metric", label: "训练步数", bind: "step" },
        { kind: "metric", label: "剩余时间", bind: "eta" },
        { kind: "sparkline", label: "Loss", bind: "loss" },
        { kind: "progress", label: "训练进度", bind: "run" },
      ],
      data: {
        load: 84,
        temp: [54, 55, 57, 56, 61, 63, 60, 59, 62, 67, 65, 64, 68, 66, 69],
        mem: 72,
        power: [150, 162, 120, 133, 160, 188, 142, 124, 154, 173, 180, 202],
        step: "768 / 1200",
        eta: "04:36",
        loss: [2.6, 2.1, 1.4, 1.5, 1.3, 1.1, 0.9, 0.71],
        run: 64,
      },
      actions: [
        { id: "try", label: "刷新" },
        { id: "next", label: "换示例" },
      ],
      rev: 3,
    });
  const cases = [
    [
      "记忆召回 · 实验进度",
      [
        { kind: "text", bind: "task" },
        { kind: "progress", bind: "pct" },
      ],
      { task: "Qwen 0.6B · 600 条样本", pct: 64 },
      "推进进度",
    ],
    [
      "GPU · 近一分钟",
      [
        { kind: "metric", label: "显存用量", bind: "vram" },
        { kind: "sparkline", bind: "trend" },
      ],
      {
        vram: "11.2 / 16 G",
        trend: [1, 2, 3, 2, 2, 4, 7, 6, 4, 5, 7, 7, 8, 7, 9, 8],
      },
      "刷新曲线",
    ],
    [
      "测试完成 · 17 条异常",
      [
        { kind: "metric", label: "Recall@5", bind: "score" },
        { kind: "text", bind: "note" },
      ],
      { score: "86.2%", note: "主要集中在语义转折类问题" },
      "查看示例",
    ],
  ];
  const [title, blocks, data, label] = cases[i];
  return mount({
    type: "ui.mount",
    id: "demo" + i,
    rev: i,
    title,
    blocks,
    data,
    actions: [
      { id: "try", label },
      { id: "next", label: "下一张" },
    ],
  });
}

export class Templates {
  private layouts = new Map<string, Layout>();
  define(input: Layout) {
    const l = validateLayout(input);
    const k = l.name + ":" + l.version;
    const old = this.layouts.get(k);
    requireOk(old ? JSON.stringify(old) === JSON.stringify(l) : this.layouts.size < 32);
    this.layouts.set(k,l);
    return l;
  }
  resolve(input: unknown) {
    const x = obj(input);
    const layout = this.layouts.get(key(x.template) + ":" + count(x.version));
    requireOk(layout);
    return mount({...x,layout});
  }
  list() {
    return Array.from(this.layouts.values());
  }
}

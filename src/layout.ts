import type { Canvas } from "rapp";
import type { Data } from "./protocol.ts";

type NumberRef = number | { bind: string; scale?: number; offset?: number };
type Node = {
  kind: "group" | "text" | "line" | "rect" | "circle" | "path" | "plot" | "bars" | "arc";
  x: NumberRef; y: NumberRef; w?: NumberRef; h?: NumberRef;
  x2?: NumberRef; y2?: NumberRef; r?: NumberRef;
  start?: NumberRef; sweep?: NumberRef;
  when?: { bind: string; equals: string | number };
  tone?: "normal" | "muted" | "faint"; stroke?: number; fill?: boolean;
  text?: string; bind?: string; prefix?: string; suffix?: string;
  size?: number; align?: "left" | "center" | "right";
  nodes?: Node[]; points?: number[]; min?: number; max?: number;
};
export type MotionLayer = {
  nodes: Node[];
  duration: number;
  rotation?: number;
  scale?: number;
  alternate?: boolean;
  iterations?: number | "infinite";
  easing?: "linear" | "easeIn" | "easeOut" | "easeInOut";
};
export type Layout = {
  layers?: MotionLayer[];
  name: string; version: number;
  fields: Record<string, "number" | "string" | "series">;
  nodes: Node[];
};
export const validKey = (v: unknown): v is string =>
  typeof v === "string" && /^[a-zA-Z][a-zA-Z0-9_-]{0,47}$/.test(v) && !(v in {});
function check(ok: unknown): asserts ok {
  if (!ok) throw Error("invalid ui.v2");
}
const numeric = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && Math.abs(n) <= 1e9;
const readable = (v: unknown): v is string => typeof v === "string" && v.length <= 160 && !/[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/.test(v);
const object = (v: unknown) => !!v && typeof v === "object" && !Array.isArray(v);
export function validateLayout(l: Layout) {
  check(validKey(l.name) && Number.isSafeInteger(l.version) && l.version > 0 && object(l.fields));
  const keys = Object.keys(l.fields);
  check(keys.length <= 64 && keys.every(k => validKey(k) && ["number","string","series"].includes(l.fields[k])));
  const ref = (v?: NumberRef) => numeric(v) || (v && typeof v === "object" &&
    validKey(v.bind) && l.fields[v.bind] === "number" && numeric(v.scale ?? 1) && numeric(v.offset ?? 0));
  let budget = 128, operations = 1024;
  function walk(nodes: Node[], depth: number) {
    check(Array.isArray(nodes) && nodes.length && depth <= 6);
    for (const n of nodes) {
      check(--budget >= 0 && ref(n.x) && ref(n.y));
      operations -= n.kind === "plot" || n.kind === "bars" ? 96 : n.kind === "arc" ? 76 : n.kind === "path" ? 64 : n.kind === "text" ? 8 : 1;
      check(operations >= 0);
      if (n.when !== undefined) check(validKey(n.when.bind) && l.fields[n.when.bind] === typeof n.when.equals &&
        (numeric(n.when.equals) || readable(n.when.equals)));
      check(["normal","muted","faint"].includes(n.tone ?? "normal"));
      if (n.stroke !== undefined) check(numeric(n.stroke) && n.stroke >= 2 && n.stroke <= 12);
      if (n.fill !== undefined) check(typeof n.fill === "boolean");
      switch(n.kind) {
        case "group": walk(n.nodes!, depth + 1); break;
        case "line": check(ref(n.x2) && ref(n.y2)); break;
        case "rect": check(ref(n.w) && ref(n.h) && ref(n.r ?? 0)); break;
        case "circle": check(ref(n.r)); break;
        case "arc": check(ref(n.r) && ref(n.start) && ref(n.sweep)); break;
        case "path": check(Array.isArray(n.points) && n.points.length >= 4 && n.points.length <= 128 && n.points.length % 2 === 0 && n.points.every(numeric)); break;
        case "text":
          check(ref(n.w) && [18,20,22,24,26,28].includes(n.size ?? 22) && ["left","center","right"].includes(n.align ?? "left"));
          check(readable(n.prefix ?? "") && readable(n.suffix ?? ""));
          check(n.bind === undefined ? readable(n.text) : validKey(n.bind) && ["number","string"].includes(l.fields[n.bind]));
          break;
        case "plot": case "bars":
          check(ref(n.w) && ref(n.h) && validKey(n.bind) && l.fields[n.bind] === "series");
          check((n.min === undefined && n.max === undefined) || (numeric(n.min) && numeric(n.max) && n.max > n.min));
          break;
        default: throw Error("unknown node");
      }
    }
  }
  walk(l.nodes, 1);
  if (l.layers !== undefined) {
    check(Array.isArray(l.layers) && l.layers.length <= 4);
    for (const layer of l.layers) {
      check(Number.isInteger(layer.duration) && layer.duration >= 500 && layer.duration <= 120000);
      const turns = layer.iterations ?? 1;
      check(turns === "infinite" || (Number.isInteger(turns) && turns >= 1 && turns <= 100));
      const rotation = layer.rotation ?? 0, scale = layer.scale ?? 1;
      check(numeric(rotation) && Math.abs(rotation) <= 360 && numeric(scale) && scale >= 0.1 && scale <= 2);
      check(rotation !== 0 || scale !== 1);
      check(layer.alternate === undefined || typeof layer.alternate === "boolean");
      check(["linear","easeIn","easeOut","easeInOut"].includes(layer.easing ?? "linear"));
      walk(layer.nodes, 1);
    }
  }
  return l;
}
export function validateData(l: Layout, data: Data) {
  check(object(data) && Object.keys(data).length === Object.keys(l.fields).length);
  for (const k of Object.keys(l.fields)) {
    const v = data[k];
    check(l.fields[k] === "number" ? numeric(v) : l.fields[k] === "string" ? readable(v) :
      Array.isArray(v) && v.length >= 2 && v.length <= 96 && v.every(numeric));
  }
}
export function drawLayout(c: Canvas, x: number, y: number, width: number, height: number, l: Layout, data: Data) {
  const scale = Math.min(width / 540, height / 220);
  const val = (v: NumberRef = 0) => typeof v === "number" ? v : Number(data[v.bind]) * (v.scale ?? 1) + (v.offset ?? 0);
  const bound = (v: number) => Math.max(-1080, Math.min(1080,v));
  function paint(nodes: Node[], ox: number, oy: number) {
    for (const n of nodes) {
      if (n.when && data[n.when.bind] !== n.when.equals) continue;
      const a = bound(ox + val(n.x)), b = bound(oy + val(n.y));
      const w = Math.max(0,bound(val(n.w))), h = Math.max(0,bound(val(n.h))), r = Math.max(0,bound(val(n.r)));
      const pen = {color: 0x44ff66, alpha: n.tone === "muted" ? 0.4 : n.tone === "faint" ? 0.2 : 1, strokeWidth: n.stroke ?? 2};
      const shape = {...pen, style: n.fill ? "fill" as const : "stroke" as const};
      switch(n.kind) {
        case "group": paint(n.nodes!,a,b); break;
        case "line": c.drawLine(pen,a,b,bound(ox+val(n.x2)),bound(oy+val(n.y2))); break;
        case "rect": if(w && h) c.drawRect(shape,a,b,w,h,r); break;
        case "circle": if(r) c.drawCircle(shape,a,b,r); break;
        case "arc": {
          const start = val(n.start) * Math.PI / 180, sweep = Math.max(-360,Math.min(360,val(n.sweep))) * Math.PI / 180;
          const steps = Math.ceil(Math.abs(sweep)*12);
          for(let i=0;i<steps;i++){
            const t = start + sweep*i/steps, u = start + sweep*(i+1)/steps;
            c.drawLine(pen,a+r*Math.cos(t),b+r*Math.sin(t),a+r*Math.cos(u),b+r*Math.sin(u));
          }
          break;
        }
        case "path": {
          const p = n.points!;
          for(let i=2;i<p.length;i+=2) c.drawLine(pen,a+bound(p[i-2]),b+bound(p[i-1]),a+bound(p[i]),b+bound(p[i+1]));
          break;
        }
        case "text": {
          const font = "default";
          const ratio = (n.size ?? 22) / Math.max(1,c.measureText("中",{font}).height);
          const available = w / ratio;
          const raw = (n.prefix ?? "") + (n.bind ? String(data[n.bind]) : n.text!) + (n.suffix ?? "");
          if (!raw || !w) break;
          const measure = (s:string) => c.measureText(s,{font});
          let text = raw;
          if(measure(raw).width > available){
            const chars = Array.from(raw);
            let lo=0, hi=chars.length;
            while(lo<hi){
              const mid=Math.ceil((lo+hi)/2);
              if(measure(chars.slice(0,mid).join("")+"…").width<=available) lo=mid;
              else hi=mid-1;
            }
            text=chars.slice(0,lo).join("")+"…";
          }
          const metrics=measure(text);
          if(metrics.width>available) break;
          const dx=(available-metrics.width)*(n.align==="right"?1:n.align==="center"?0.5:0);
          c.save();
          c.translate(a,b);
          c.scale(ratio,ratio);
          c.drawText({...pen,font,style:"fill"},text,dx,0,metrics.baselineY);
          c.restore();
          break;
        }
        case "plot": case "bars": {
          const values=data[n.bind!] as number[];
          const low=n.min ?? Math.min(...values), high=n.max ?? Math.max(...values);
          const dy=(v:number)=>high===low?h/2:h*Math.max(0,Math.min(1,(v-low)/(high-low)));
          const dx=w/(values.length-(n.kind==="plot"?1:0));
          values.forEach((v,i)=>{
            if(n.kind==="bars"){
              if(dy(v)>0) c.drawRect(pen,a+i*dx,b+h-dy(v),dx*0.76,dy(v));
            } else if(i) c.drawLine(pen,a+(i-1)*dx,b+h-dy(values[i-1]),a+i*dx,b+h-dy(v));
          });
        }
      }
    }
  }
  if(scale<=0) return;
  c.save();
  try {
    c.translate(x+(width-540*scale)/2,y+(height-220*scale)/2);
    c.scale(scale,scale);
    c.clipRect(16,8,508,204);
    paint(l.nodes,0,0);
  } finally { c.restore(); }
}

// Vite entry for the official preview. The capture script supplies layout.ts and the Skill fixtures.
import { applyCanvasSize, glassesCanvas } from "@shared/devices";
import "@shared/tokens/glasses.css";
import { drawLayout, validateLayout, validateData } from "./layout";
import status from "./examples/status.json";
import build from "./examples/build.json";
import monitor from "./examples/monitor.json";
import metrics from "./examples/metrics.json";
import windowSky from "./examples/window.json";
import view from "./examples/view.json";

const en = new URLSearchParams(location.search).get("lang") === "en";
const name = import.meta.env.VITE_FEATURE;
const [layout, sample] = {
  build: [status, build],
  monitor: [monitor, metrics],
  window: [windowSky, view],
}[name];
const data = { ...sample.data };
if (en && name === "build") {
  Object.assign(data, {
    title: "Mobile UI redesign",
    stage: "Development build verified",
    detail: "Tests passed · Device review pending",
  });
}
if (en && name === "monitor") {
  Object.assign(data, {
    caption: "Demo data", loadLabel: "GPU load", tempLabel: "Core temp",
    vramLabel: "VRAM", powerLabel: "Power",
  });
}
validateLayout(layout);
validateData(layout, data);

const canvas = document.createElement("canvas");
canvas.width = glassesCanvas.width;
canvas.height = glassesCanvas.height;
applyCanvasSize(canvas, canvas.width, canvas.height);
document.body.className = "hud-page";
canvas.className = "hud-canvas";
document.querySelector("#app")!.appendChild(canvas);
const ctx = canvas.getContext("2d")!;

// Browser font metrics approximate the host's default font.
ctx.font = '24px "PingFang SC", "Helvetica Neue", sans-serif';
ctx.textBaseline = "alphabetic";
function paint(p) {
  ctx.globalAlpha = p.alpha ?? 1;
  ctx.fillStyle = ctx.strokeStyle = "#" + p.color.toString(16).padStart(6, "0");
  ctx.lineWidth = p.strokeWidth ?? 2;
}
const adapter = {
  save() { ctx.save(); },
  restore() { ctx.restore(); },
  translate(x, y) { ctx.translate(x, y); },
  scale(x, y) { ctx.scale(x, y); },
  clipRect(x, y, w, h) {
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();
  },
  drawLine(p, x, y, x2, y2) {
    paint(p);
    ctx.beginPath();
    ctx.moveTo(x, y);
    ctx.lineTo(x2, y2);
    ctx.stroke();
  },
  drawCircle(p, x, y, r) {
    paint(p);
    ctx.beginPath();
    ctx.arc(x, y, r, 0, 2 * Math.PI);
    p.style === "stroke" ? ctx.stroke() : ctx.fill();
  },
  drawRect(p, x, y, w, h, r = 0) {
    paint(p);
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, r);
    p.style === "stroke" ? ctx.stroke() : ctx.fill();
  },
  measureText(t) {
    return { width: ctx.measureText(t).width, height: 24, baselineY: 20 };
  },
  drawText(p, t, x, y, b) {
    paint(p);
    ctx.fillText(t, x, y + b);
  },
};

// Freeze every layer at the cloud's first maximum. Other cycles retain their own timing.
const { width, height } = canvas;
drawLayout(adapter, 0, 0, width, height, layout, data);
const time = layout.layers?.[0]?.duration ?? 0;
for (const layer of layout.layers ?? []) {
  const effect = new KeyframeEffect(null, [], {
    duration: layer.duration,
    iterations: layer.iterations === "infinite" ? Infinity : layer.iterations ?? 1,
    direction: layer.alternate ? "alternate" : "normal",
    easing: {easeIn: "ease-in", easeOut: "ease-out", easeInOut: "ease-in-out"}[layer.easing] ?? "linear",
    fill: "both",
  });
  const timeline = new Animation(effect);
  timeline.currentTime = time;
  const phase = effect.getComputedTiming().progress ?? 0;
  const scale = 1 + ((layer.scale ?? 1) - 1) * phase;
  ctx.save();
  ctx.translate(width / 2, height / 2);
  ctx.rotate((layer.rotation ?? 0) * Math.PI / 180 * phase);
  ctx.scale(scale, scale);
  ctx.translate(-width / 2, -height / 2);
  drawLayout(adapter, 0, 0, width, height, { ...layout, nodes: layer.nodes }, data);
  ctx.restore();
}
canvas.setAttribute("data-capture-root", "");

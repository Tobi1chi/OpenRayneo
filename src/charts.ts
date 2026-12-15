import type { Canvas } from "rapp";
import type { Block } from "./protocol";
export function pages(blocks: Block[]) {
  const result: Block[][][] = [];
  let page: Block[][] = [];
  for (const b of blocks) {
    const prev = page[page.length - 1];
    if (
      prev &&
      prev.length === 1 &&
      prev[0].kind !== "text" &&
      b.kind !== "text"
    )
      prev.push(b);
    else {
      if (page.length === 2) {
        result.push(page);
        page = [];
      }
      page.push([b]);
    }
  }
  if (page.length) result.push(page);
  return result;
}
// All coordinates are relative to the supplied drawing origin. No Path or SVG dependency.
export function plot(
  c: Pick<Canvas, "drawLine" | "drawRect" | "drawCircle">,
  x: number,
  y: number,
  kind: string,
  values: readonly number[],
) {
  const ink = 0xe1fff5,
    dim = 0x508478;
  const stroke = (
    a: number,
    b: number,
    d: number,
    e: number,
    color = ink,
    w = 2,
  ) => c.drawLine({ color, strokeWidth: w }, x + a, y + b, x + d, y + e);
  const last = values[values.length - 1];
  if (kind === "gauge") {
    for (let i = 0; i < 24; i++) {
      const theta = ((150 + (i * 240) / 23) * Math.PI) / 180;
      const u = Math.cos(theta),
        v = Math.sin(theta);
      stroke(
        26 + 15 * u,
        25 + 15 * v,
        26 + 21 * u,
        25 + 21 * v,
        i < Math.round(last * 0.24) ? ink : dim,
        3,
      );
    }
    const a = ((150 + last * 2.4) * Math.PI) / 180;
    stroke(26, 25, 26 + 13 * Math.cos(a), 25 + 13 * Math.sin(a));
    c.drawCircle({ color: ink }, x + 26, y + 25, 2.7);
    return;
  }
  if (kind === "progress") {
    for (let i = 0; i < 20; i++)
      c.drawRect(
        { color: i < Math.round(last / 5) ? ink : dim },
        x + 2 + i * 5,
        y + 6,
        3,
        12,
      );
    return;
  }
  const n = values.length,
    lo = Math.min(...values),
    hi = Math.max(...values);
  if (kind === "histogram") {
    const step = 100 / n;
    values.forEach((v, i) => {
      const h = hi > 0 ? Math.round((22 * v) / hi) : 0;
      c.drawRect(
        { color: h ? ink : dim },
        x + 2 + i * step,
        y + 24 - Math.max(1, h),
        Math.max(1, step * 0.78),
        Math.max(1, h),
      );
    });
    return;
  }
  const py = (v: number) => (hi === lo ? 13 : 23 - ((v - lo) * 20) / (hi - lo));
  for (let i = 1; i < n; i++)
    stroke(
      2 + ((i - 1) * 99) / (n - 1),
      py(values[i - 1]),
      2 + (i * 99) / (n - 1),
      py(values[i]),
    );
  c.drawCircle({ color: ink }, x + 101, y + py(last), 2.6);
}

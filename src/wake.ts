// Personal phrase recognizer. 20 ms frames at 16 kHz. No network or storage.
export type Template = Float32Array[];
const N = 512,
  S = 320;
const win = Float32Array.from(
  { length: S },
  (_, i) => 0.54 - 0.46 * Math.cos((2 * Math.PI * i) / (S - 1)),
);
const cos = Float32Array.from({ length: N }, (_, i) =>
  Math.cos((2 * Math.PI * i) / N),
);
const sin = Float32Array.from({ length: N }, (_, i) =>
  Math.sin((2 * Math.PI * i) / N),
);
const edges = Array.from({ length: 24 }, (_, i) =>
  Math.round(
    ((Math.exp(Math.log(810 / 700) + (i * Math.log(7600 / 810)) / 23) - 1) *
      700 *
      N) /
      16000,
  ),
);
const basis = Array.from({ length: 12 }, (_, i) =>
  Float32Array.from({ length: 22 }, (_, j) =>
    Math.cos(((i + 1) * Math.PI * (j + 0.5)) / 22),
  ),
);
export function features(x: Int16Array) {
  const a = new Float32Array(N),
    b = new Float32Array(N);
  for (let i = 0, j = 0; i < N; i++) {
    if (i < S) a[j] = (x[i] - 0.95 * (x[i - 1] || 0)) * win[i];
    let k = N >> 1;
    while (j & k) {
      j ^= k;
      k >>= 1;
    }
    j |= k;
  }
  for (let h = 1; h < N; h *= 2)
    for (let i = 0; i < N; i += 2 * h)
      for (let j = 0; j < h; j++) {
        const p = i + j,
          q = p + h,
          t = (j * N) / (2 * h),
          u = cos[t] * a[q] + sin[t] * b[q],
          v = cos[t] * b[q] - sin[t] * a[q];
        a[q] = a[p] - u;
        b[q] = b[p] - v;
        a[p] += u;
        b[p] += v;
      }
  const f = new Float32Array(12);
  for (let m = 0; m < 22; m++) {
    const l = edges[m],
      p = edges[m + 1],
      r = edges[m + 2];
    let energy = 1;
    for (let j = l + 1; j < r; j++)
      energy +=
        (a[j] * a[j] + b[j] * b[j]) *
        (j <= p ? (j - l) / (p - l) : (r - j) / (r - p));
    for (let j = 0; j < f.length; j++) f[j] += Math.log(energy) * basis[j][m];
  }
  const norm = Math.max(1, Math.hypot(...f));
  for (let i = 0; i < f.length; i++) f[i] /= norm;
  return f;
}
export function distance(a: Template, b: Template) {
  const n = a.length,
    m = b.length;
  if (!n || !m || Math.max(m, n) > Math.min(m, n) * 1.65) return 1;
  let prev = new Float64Array(m + 1).fill(Infinity);
  prev[0] = 0;
  for (let i = 1; i <= n; i++) {
    const cur = new Float64Array(m + 1).fill(Infinity);
    for (
      let j = Math.max(1, Math.floor((i * m) / n - m * 0.26));
      j <= Math.min(m, Math.ceil((i * m) / n + m * 0.26));
      j++
    ) {
      let d = 0;
      for (let k = 0; k < 12; k++) d += (a[i - 1][k] - b[j - 1][k]) ** 2;
      cur[j] =
        d * 0.5 + Math.min(prev[j - 1], prev[j] + 0.035, cur[j - 1] + 0.035);
    }
    prev = cur;
  }
  return prev[m] / Math.max(m, n);
}
export function threshold(refs: Template[]) {
  const d = [
    distance(refs[0], refs[1]),
    distance(refs[1], refs[2]),
    distance(refs[0], refs[2]),
  ].sort((a, b) => a - b)[1];
  return Math.min(0.245, Math.max(0.105, d * 1.36 + 0.018));
}
export class Resample {
  private sum = 0;
  private phase = 0;
  private frame = new Int16Array(S);
  private pos = 0;
  feed(
    bytes: Uint8Array,
    rate: number,
    channels: number,
    out: (f: Int16Array) => void,
  ) {
    if (
      ![8000, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 96000].includes(
        rate,
      ) ||
      ![1, 2, 4].includes(channels) ||
      bytes.length % (2 * channels)
    )
      throw Error("PCM");
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    for (let i = 0; i < bytes.length;) {
      let v = 0;
      for (let c = 0; c < channels; c++, i += 2)
        v += dv.getInt16(i, true) / channels;
      let left = 16000;
      while (left > 0) {
        const step = Math.min(left, rate - this.phase);
        this.sum += v * step;
        this.phase += step;
        left -= step;
        if (this.phase === rate) {
          this.frame[this.pos++] = Math.round(this.sum / rate);
          this.phase = 0;
          this.sum = 0;
          if (this.pos === S) {
            const f = this.frame;
            this.frame = new Int16Array(S);
            this.pos = 0;
            out(f);
          }
        }
      }
    }
  }
}
export type Mode = "train" | "listen" | "command" | "busy";
export class Detector {
  refs: Template[] = [];
  mode: Mode = "train";
  private noise = 60;
  private phrase: Template = [];
  private silence = 0;
  private tooLong = false;
  private age = 0;
  private speech = 0;
  private clip: Int16Array[] = [];
  private recent: Int16Array[] = [];
  private notify: (s: string) => void;
  private submit: (audio: Uint8Array) => void;
  constructor(
    notify: (s: string) => void,
    submit: (audio: Uint8Array) => void,
  ) {
    this.notify = notify;
    this.submit = submit;
  }
  reset() {
    this.age = this.silence = this.speech = 0;
    this.tooLong = false;
    this.phrase = [];
    this.clip = [];
    this.recent = [];
    this.mode = this.refs.length === 3 ? "listen" : "train";
    this.notify(
      this.mode === "listen"
        ? "等待唤醒"
        : "请说第 " + (this.refs.length + 1) + " 遍",
    );
  }
  command() {
    this.reset();
    this.mode = "command";
    this.notify("请说指令");
  }
  feed(frame: Int16Array) {
    if (this.mode === "busy") return;
    let energy = 0;
    for (const v of frame) energy += v * v;
    const rms = Math.sqrt(energy / frame.length),
      loud = rms > Math.max(115, Math.min(2200, 3.1 * this.noise));
    if (!loud) this.noise = 0.96 * this.noise + 0.04 * rms;
    this.silence = loud ? 0 : this.silence + 1;
    if (this.mode === "command") {
      this.age++;
      if (!this.speech && !loud) {
        this.recent.push(frame);
        if (this.recent.length > 8) this.recent.shift();
        if (this.age >= 300) this.reset();
        return;
      }
      if (!this.speech) this.clip = this.recent.slice();
      this.clip.push(frame);
      if (loud) this.speech++;
      if (this.age >= 750 || this.silence >= 40) {
        if (this.speech < 10) {
          this.reset();
          return;
        }
        this.mode = "busy";
        this.notify("正在处理");
        const pcm = new Uint8Array(this.clip.length * S * 2);
        this.clip.forEach((f, i) =>
          pcm.set(new Uint8Array(f.buffer), i * S * 2),
        );
        this.clip = [];
        this.recent = [];
        this.submit(pcm);
      }
      return;
    }
    if (!this.phrase.length && !loud) return;
    if (this.phrase.length >= 140) this.tooLong = true;
    if (!this.tooLong) this.phrase.push(features(frame));
    if (this.silence < 17) return;
    const q = this.tooLong ? [] : this.phrase.slice(0, -17);
    this.phrase = [];
    this.tooLong = false;
    if (q.length < 16 || q.length > 120) {
      if (this.mode === "train")
        this.notify("请重说 " + (this.refs.length + 1) + "/3");
      return;
    }
    if (this.mode === "train") {
      if (
        this.refs.length &&
        Math.min(...this.refs.map((r) => distance(q, r))) > 0.25
      ) {
        this.notify("请重说 " + (this.refs.length + 1) + "/3");
        return;
      }
      this.refs.push(q);
      this.reset();
      return;
    }
    const d = this.refs.map((r) => distance(q, r)).sort((a, b) => a - b)[1];
    if (d <= threshold(this.refs)) this.command();
  }
}

import {
  Button, Column, Dimension, ForEach, Icon, Progress, Row, Scroll, Space, Text,
  type IconName, type ListState, type Statable, type State, type UI,
} from "rapp";
import type { MotionLayer } from "./layout";
import { Surface } from "./surface";
import type { Choice, Frame, Line } from "./main";


interface PhoneProps {
  calibration: State<string>;
  calibrate: () => void;
  connected: State<boolean>;
  info: State<string>;
  source: State<string>;
  title: State<string>;
  page: State<string>;
  rows: ListState<Line[]>;
  scene: Statable<Frame>;
  layers: ListState<MotionLayer>;
  choices: ListState<Choice>;
  choose: (choice: Choice) => void;
  feedback: State<string>;
  scan: () => void;
  disconnect: () => void;
}

const pa = {
  bg: 0xf6f6fa, card: 0xffffff, ink: 0x15161e, muted: 0x6e6f7e,
  secondary: 0x4a4b5a, divider: 0xf0f0f4, indigo: 0x3e4bd0, soft: 0xe8eaff,
  green: 0x1b7a43, greenSoft: 0xe2f5e9, danger: 0xc23a2b,
};
const full = Dimension.percent(1);
const panel = { width: full, padding: 18, borderRadius: 22, background: pa.card };

function badge(connected: boolean): UI {
  return Row({ align: "center" }, [
    Icon({ name: connected ? "check" : "computer", size: 16, color: connected ? pa.green : pa.indigo }),
    Space(6),
    Text({ str: connected ? "电脑已连接" : "电脑未连接" })
      .style({ fontSize: 13, textColor: connected ? pa.green : pa.indigo }),
  ]).style({
    padding: { left: 12, right: 12, top: 7, bottom: 7 }, borderRadius: 18,
    background: connected ? pa.greenSoft : pa.soft,
  });
}

function pairing(p: PhoneProps): UI {
  return Column({}, [
    Text({ str: "连接电脑" }).style({ fontSize: 23, textColor: pa.ink }),
    Space(6),
    Text({ str: p.info }).style({ width: full, fontSize: 15, textColor: pa.secondary }),
    Space(18),
    Button({ label: "扫码连接", icon: "scan" }).design({ kind: "primary" })
      .style({
        width: full, height: 50, borderRadius: 16, fontSize: 17, textColor: pa.card,
        background: { normal: pa.indigo, focused: 0x303aa5 },
      }).onClick(p.scan),
  ]).style({ ...panel, borderRadius: 28 });
}

function preview(p: PhoneProps): UI {
  return Column({}, [
    Row({ align: "center", justify: "between" }, [
      Text({ str: p.source }).style({ fontSize: 14, textColor: pa.indigo }),
      Text({ str: p.page }).style({ fontSize: 13, textColor: pa.muted }),
    ]).style({ width: full }),
    Space(6),
    Text({ str: p.title }).style({ width: full, fontSize: 23, textColor: pa.ink }),
    p.scene.get().json ? [Space(12), Surface(p.scene, p.layers)] : ForEach(p.rows, (row) => {
      Space(12);
      Row({ justify: "between" }, [
        ForEach(row, (line) => {
          if (line.kind === "text") {
            Text({ str: line.text }).style({ width: full, fontSize: 16, textColor: pa.secondary });
          } else {
            Column({}, [
              Text({ str: line.label }).style({
                width: full, fontSize: 13, textColor: pa.muted,
              }),
              Space(3),
              Text({ str: line.text }).style({
                width: full, fontSize: 19, textColor: pa.ink,
              }),
              line.kind === "progress" || line.kind === "gauge" ? [
                Space(6),
                Progress({ value: line.percent, min: 0, max: 100 }).style({
                  width: full, height: 6, trackHeight: 6,
                  trackColor: pa.soft, fillColor: pa.indigo,
                }),
              ] : null,
            ]).style({
              width: row.length === 1 ? full : Dimension.percent(0.48),
              padding: 11, borderRadius: 14, background: pa.bg,
            });
          }
        }),
      ]).style({ width: full });
    }),
    ForEach(p.choices, (choice) => {
      Space(6);
      Row({ align: "center", justify: "between" }, [
        Text({ str: choice.label }).style({ fontSize: 16, textColor: pa.indigo }),
        Icon({ name: choice.turn ? "apps" : "chevron", size: 18, color: pa.indigo }),
      ]).style({
        width: full, height: 44, focusable: true, borderRadius: 12,
        padding: { left: 14, right: 14 },
        background: { normal: choice.turn ? pa.bg : pa.soft, focused: 0xd5d9ff },
      }).onClick(() => p.choose(choice));
    }),
    p.feedback.get() ? [
      Space(10),
      Text({ str: p.feedback }).style({ width: full, fontSize: 14, textColor: pa.ink }),
    ] : null,
    p.connected.get() ? [
      Space(14),
      Text({ str: p.info }).style({ width: full, fontSize: 13, textColor: pa.muted }),
    ] : null,
  ]).style(panel);
}

function setting(icon: IconName, label: string, detail: State<string> | string, click: () => void): UI {
  return Row({ align: "center", justify: "between" }, [
    Row({ align: "center" }, [
      Icon({ name: icon, size: 20, color: pa.indigo }),
      Space(10),
      Text({ str: label }).style({ fontSize: 16, textColor: pa.ink }),
    ]),
    Row({ align: "center" }, [
      Text({ str: detail }).style({ fontSize: 14, textColor: pa.secondary }),
      Space(6),
      Icon({ name: "chevron", size: 15, color: pa.muted }),
    ]),
  ]).style({
    width: full, height: 56, focusable: true, borderRadius: 12,
    background: { normal: pa.card, focused: pa.soft },
  }).onClick(click);
}

function disabledVoice(): UI {
  return Row({align:"center", justify:"between"}, [
    Text({str:"语音输入"}).style({fontSize:16,textColor:pa.muted}),
    Text({str:"暂未开放"}).style({fontSize:14,textColor:pa.muted}),
  ]).style({width:full,height:56,opacity:0.65,disabled:true,focusable:false});
}

export function PhonePage(p: PhoneProps): UI {
  return Scroll({ axis: "vertical" }, [
    Column({}, [
      Row({ align: "center", justify: "between" }, [
        Text({ str: "眼镜显示" }).style({ fontSize: 28, textColor: pa.ink }),
        p.connected.get() ? badge(true) : badge(false),
      ]).style({ width: full }),
      Space(20),
      p.connected.get() ? preview(p) : [
        pairing(p),
        p.source.get() ? [Space(14), preview(p)] : null,
      ],
      Space(14),
      Column({}, [
        setting("settings", "眼镜旋钮", p.calibration, p.calibrate),
        Row({}).style({ width: full, height: 1, background: pa.divider }),
        disabledVoice(),
      ]).style({
        ...panel, padding: { left: 16, right: 16, top: 4, bottom: 4 },
      }),
      p.connected.get() ? [
        Space(14),
        Button({ label: "断开连接" }).design({ kind: "quiet" }).style({
          width: full, height: 48, borderRadius: 16, fontSize: 15, textColor: pa.danger,
          background: { normal: pa.card, focused: 0xfde7e4 },
        }).onClick(p.disconnect),
      ] : null,
      Space(22),
    ]).style({ width: full, padding: 20 }),
  ]).style({ width: full, height: full, background: pa.bg });
}

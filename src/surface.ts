import { Custom, Dimension, ForEach, Stack, type BoundCustomOptions, type ListState, type Statable, type UI } from "rapp";
import { drawLayout, type Layout, type MotionLayer } from "./layout";
import type { Frame } from "./main";
import type { Data } from "./protocol";

// Each overlay is recorded once. The host animates the node transform without
// modifying data bindings, running JS timers or requesting another WSS frame.
function plane(scene: Statable<Frame>, height?: number, layer?: MotionLayer): UI {
  const options: BoundCustomOptions<Frame> = {
    bind: scene,
    measure: ({ constraints: { minWidth = 0, maxWidth = 540, minHeight = 0, maxHeight = 220 } }) => {
      const width = Math.max(minWidth, Math.min(540, maxWidth));
      return {width, height: height ?? Math.max(minHeight, Math.min(maxHeight, Math.round(width * 220 / 540)))};
    },
    draw: ({canvas, rect, context}) => {
      if (!rect || !context.json) return;
      const {layout, data}: {layout: Layout; data: Data} = JSON.parse(context.json);
      drawLayout(canvas, rect.x, rect.y, rect.width, rect.height,
        layer ? {...layout, nodes:layer.nodes} : layout, data);
    },
  };
  const style = height ? {width:540, height} : {width:Dimension.percent(1)};
  if (!layer) return Custom(options).style(style);
  const scale = {from:1, to:layer.scale ?? 1};
  return Custom(options).style(style).animate({
    rotation:{from:0, to:layer.rotation ?? 0}, scaleX:scale, scaleY:scale,
  }, {
    duration:layer.duration, easing:layer.easing ?? "linear",
    iterations:layer.iterations ?? 1, alternate:layer.alternate ?? false,
  });
}

export function Surface(scene: Statable<Frame>, layers: ListState<MotionLayer>, height?: number): UI {
  return Stack({gravity:"center"}, [
    plane(scene,height),
    ForEach(layers, layer => { plane(scene,height,layer); }, layer => (layer as MotionLayer & {instance:string}).instance),
  ]).style(height ? {width:540, height, background:0x000000} :
    {width:Dimension.percent(1), background:0x000000, borderRadius:8});
}

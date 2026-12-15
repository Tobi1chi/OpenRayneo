import { Templates, mount, update } from "../src/protocol.ts";

export function frame(c) {
  if (!c.layout) return {type:"ui.mount", ...c};
  const {id, title, rev, seq, data, layout} = c;
  return {type:"ui.present", id, title, rev, seq, data, template:layout.name, version:layout.version};
}
function size(message) {
  if (JSON.stringify(message).length > (message.type==="ui.define" ? 32768 : 8192))
    throw Error("frame too large");
}
export class Deck {
  templates = new Templates();
  cards = new Map();
  history = [];
  revision = 1;
  get current() { return this.cards.get(this.history.at(-1)); }
  select(id) {
    this.history = this.history.filter(k => k !== id);
    this.history.push(id);
  }
  turn(delta) {
    const order = [...this.cards.keys()];
    const id = order[order.indexOf(this.current?.id) + delta];
    if (!id || Math.abs(delta)!==1) return false;
    this.select(id);
    return true;
  }
  apply(x) {
    if(x.type==="ui.define"){
      const message = {type:x.type,layout:x.layout};
      size(message);
      this.templates.define(x.layout);
      return {message};
    }
    const previous = this.cards.get(x.id);
    if(x.type==="ui.present" || x.type==="ui.mount"){
      const input = {...x,rev:this.revision+1,seq:0};
      const c = x.type==="ui.present" ? this.templates.resolve(input) : mount(input);
      const message = frame(c);
      size(message);
      // V1 producers expect one replaceable slot. Each V2 id owns its own slot.
      const replace = !c.layout && [...this.cards.values()].find(v=>!v.layout);
      if(previous && !!previous.layout !== !!c.layout) throw Error("id collision");
      if(!previous && !replace && this.cards.size>=16) throw Error("deck full");
      if(replace) this.remove(replace.id);
      this.cards.set(c.id,c);
      this.revision++;
      this.select(c.id);
      return {message,card:c};
    }
    if(!previous || previous.rev !== x.rev) throw Error("stale card");
    const visible = previous===this.current;
    if(x.type==="ui.state"){
      const c = update(previous,x);
      size(frame(c));
      this.cards.set(c.id,c);
      return {card:c,message:visible ? {type:x.type,id:c.id,rev:c.rev,seq:c.seq,data:x.data} : null};
    }
    if(x.type==="ui.focus"){
      this.select(previous.id);
      return {message:frame(previous),card:previous};
    }
    if(x.type==="ui.unmount"){
      this.remove(previous.id);
      return {message:visible ? this.current ? frame(this.current) : {type:x.type,id:x.id,rev:x.rev} : null};
    }
    throw Error("unknown operation");
  }
  remove(id) {
    this.cards.delete(id);
    this.history = this.history.filter(k => k !== id);
  }
}

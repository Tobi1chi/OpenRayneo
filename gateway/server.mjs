import {isIPv4} from "node:net"
import { channel, setupVoice } from "./voice.mjs";
import https from "node:https";
import http from "node:http";
import os from "node:os";
import { randomBytes, X509Certificate } from "node:crypto";
import { pathToFileURL } from "node:url";
import { WebSocketServer } from "ws";
import QR from "qrcode";
import selfsigned from "selfsigned";
import { click } from "../src/protocol.ts";
import { Deck, frame } from "./deck.mjs";

export async function start(ip, port = 7443, localPort = 8769, voice = null) {
  const keys = await selfsigned.generate([{ name: "commonName", value: ip }], {
    keySize: 2048,
    algorithm: "sha256",
    extensions: [
      { name: "basicConstraints", cA: false },
      { name: "subjectAltName", altNames: [{ type: 7, ip }] },
    ],
  });
  const fp = new X509Certificate(keys.cert).fingerprint256
    .replaceAll(":", "")
    .toLowerCase();
  const token = randomBytes(24).toString("hex"),
    secret = randomBytes(24).toString("hex");
  const deck = new Deck();
  let active = null,
    applied = null,
    wire = 1,
    counter = 0;

  const events = [],
    seen = new Set();
  const send = (x) => {
    if (active?.readyState === 1) active.send(JSON.stringify(x));
  };
  const snapshot = () => {
    applied = null;
    if (deck.current) send(frame(deck.current));
  };
  const tls = https.createServer(
    { cert: keys.cert, key: keys.private },
    (_, res) => res.writeHead(404).end(),
  );
  const wss = new WebSocketServer({
    server: tls,
    path: voice ? "/voice" : "/ui",
    maxPayload: 8192,
  });
  wss.on("connection", (ws) => {
    const mic = channel(voice, (x) => {
      if (active === ws) send(x);
    });
    ws.on("error", () => ws.terminate());
    const t = setTimeout(() => ws.terminate(), 8000);
    ws.on("close", () => {
      clearTimeout(t);
      mic.stop();
      if (active === ws) { active = null; applied = null; }
    });
    ws.on("message", (raw, binary) => {
      let x;
      try {
        if (binary) {
          if (active !== ws) return ws.close(1008);
          mic.handle(raw);
          return;
        }
        x = JSON.parse(raw.toString());
        if (ws !== active) {
          if (x.type !== "hello" || x.token !== token) return ws.close(1008);
          if (x.wire !== 2 && [...deck.cards.values()].some(c => c.layout || !c.actions.length)) return ws.close(1008,"upgrade rApp");
          wire = x.wire === 2 ? 2 : 1;
          clearTimeout(t);
          active?.terminate();
          active = ws;
          applied = null;
          send({ type: "ready", voice: !!voice });
          if(wire===2) for(const layout of deck.templates.list()) send({type:"ui.define",layout});
          snapshot();
          return;
        }
        if (voice) {
          mic.handle(x);
          return;
        }
        const card = deck.current;
        if(x.type==="ui.turn" && wire===2){
          if((x.delta===1 || x.delta===-1) && deck.turn(x.delta)) snapshot();
          return;
        }
        if (x.type === "ui.applied") {
          if (card && x.id === card.id && x.rev === card.rev && x.seq === card.seq)
            applied = { id: card.id, rev: card.rev, seq: card.seq };
          return;
        }
        if (!card) throw Error();
        const e = click(card, x);
        if (!seen.has(e.eventId)) {
          seen.add(e.eventId);
          if (seen.size > 512) seen.delete(seen.values().next().value);
          events.push({ ...e, cursor: ++counter });
          if (events.length > 256) events.shift();
          console.log("Action", e.id, e.action);
        }
        send({ type: "ui.ack", eventId: e.eventId, ok: true });
      } catch {
        if (binary || String(x?.type).startsWith("voice.")) {
          mic.stop();
          ws.close(1008);
          return;
        }
        if (ws === active)
          send({ type: "ui.ack", eventId: x?.eventId, ok: false });
        else ws.close(1008);
      }
    });
  });
  const api = http.createServer(async (req, res) => {
    const reply = (code, data) =>
      res
        .writeHead(code, {
          "Content-Type": "application/json",
          "Cache-Control": "no-store",
        })
        .end(JSON.stringify(data));
    if (req.headers.authorization !== "Bearer " + secret)
      return reply(401, { error: "unauthorized" });
    try {
      const url = new URL(req.url, "http://localhost");
      if (req.method === "GET" && url.pathname === "/events")
        return reply(
          200,
          events.filter(
            (e) => e.cursor > Number(url.searchParams.get("after")),
          ),
        );
      if (req.method === "GET" && url.pathname === "/status")
        return reply(200, { connected: active?.readyState === 1, wire:active ? wire : null, card:deck.current ? frame(deck.current) : null,
          cards:[...deck.cards.values()].map(({id,title,rev,seq,layout})=>({id,title,rev,seq,template:layout?.name,version:layout?.version})),
          templates:deck.templates.list().map(({name,version})=>({name,version})), applied, cursor: counter });
      if (req.method !== "POST" || url.pathname !== "/ui")
        return reply(404, { error: "route" });
      let body = "";
      req.setEncoding("utf8");
      for await (const part of req) {
        body += part;
        if (body.length > 32768) return reply(413, { error: "size" });
      }
      const x = JSON.parse(body);
      if (x.type !== "ui.define" && body.length > 8192) return reply(413,{error:"size"});
      if (active && wire===1 && (x.type==="ui.present" || x.type==="ui.define" || (x.type==="ui.mount" && x.actions?.length===0)))
        return reply(409,{error:"requires Wire v2 rApp"});
      const {message,card} = deck.apply(x);
      if(message){
        if(message.type!=="ui.define") applied=null;
        send(message);
      }
      reply(200, { rev:card?.rev ?? deck.revision, connected: !!active, seq: card?.seq, cursor: counter });
    } catch {
      reply(400, { error: "invalid card, stale revision or sequence" });
    }
  });
  const listen = (srv, host, p) =>
    new Promise((ok, no) => srv.once("error", no).listen(p, host, ok));
  await listen(tls, ip, port);
  if (!voice) try {
    await listen(api, "127.0.0.1", localPort);
  } catch (e) {
    tls.close();
    throw e;
  }
  return {
    pair: { fp, token, url: "wss://" + ip + ":" + tls.address().port + (voice ? "/voice" : "/ui") },
    secret,
    cert: keys.cert,
    endpoint: voice ? null : "http://127.0.0.1:" + api.address().port,
    close() {
      voice?.close?.();
      for (const ws of wss.clients) ws.terminate();
      wss.close();
      tls.close();
      if (!voice) api.close();
    },
  };
}
if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const privateIP = /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/
  let ip=process.argv[2]
  if(!ip){
   try{ip=Object.values(os.networkInterfaces()).flat().find(x=>x.family==="IPv4"&&privateIP.test(x.address))?.address}catch{}
  }
  if(!ip||isIPv4(ip)===false||(!privateIP.test(ip)&&ip!=="127.0.0.1"))throw Error("请显式指定本机私网 IPv4，例如 npm run voice -- 192.168.5.8")
  const v = process.env.VOICE === "1" ? await setupVoice() : null;
  const g = await start(ip, v ? 7444 : 7443, 8769, v).catch((e) => {
    v?.close();
    throw e;
  });
  process.once("SIGINT", () => g.close());
  process.once("SIGTERM", () => g.close());
  console.log("仅限可信局域网，勿分享配对码或密钥。手机扫码连接", g.pair.url);
  console.log(
    await QR.toString(JSON.stringify(g.pair), {
      type: "terminal",
      small: true,
    }),
  );
  if (v) console.log("语音服务 SHA256",g.pair.fp);
  else console.log(
    "SHA256",
    g.pair.fp,
    "\n本机 API",
    g.endpoint,
    "\nOPENRAYNEO_KEY=" + g.secret,
  );
}

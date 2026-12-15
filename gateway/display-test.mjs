// Run from project root. Real gateway + controller + original app handlers.
// Mock only native components, timers, microphone and scanner/WSS host bindings.
import {start} from './server.mjs'
import {WebSocket} from 'ws'
import {readFileSync} from 'node:fs'
import {promisify} from 'node:util'
import {execFile} from 'node:child_process'
import {transformSync} from 'esbuild'
import * as protocol from '../src/protocol.ts'
import {pages} from '../src/charts.ts'
import assert from 'node:assert/strict'
import {once} from 'node:events'
const gateway=await start("127.0.0.1",0,8769)
const cli=async(...args)=>JSON.parse((await promisify(execFile)(process.env.PYTHON||'python3',[process.env.DISPLAY_CLI||'gateway/display.py',...args],{env:{...process.env,OPENRAYNEO_KEY:gateway.secret},timeout:6000})).stdout)
let fail=false,drop=false,callback,actual
const wait=async fn=>{for(let i=0;i<100;i++){if(fn())return;await new Promise(r=>setTimeout(r,20))}throw Error('app timeout')}
class Host{
 onClose(fn){this.closeFn=fn}
 onMessage(fn){this.read=fn}
 async connect(){actual=this.ws=new WebSocket(gateway.pair.url,{ca:gateway.cert});this.ws.on('message',x=>this.read(x.toString()));this.ws.on('close',this.closeFn);await once(this.ws,'open')}
 async close(){this.ws.close()}
 async send(s){if(JSON.parse(s).type==='ui.action'){if(fail)throw Error('offline');if(drop)return}this.ws.send(s)}
}
try{
const src=readFileSync('src/main.ts','utf8')
const code=src.slice(src.indexOf('@State'),src.indexOf('function Chart(')).replace(/@State/g,'')
const mock={...protocol,pages,WebSocketClient:Host,webSocketTrust:{authorize:async()=>{}},scanner:{scan:async()=>({text:JSON.stringify({...gateway.pair,url:'wss://127.0.0.1:7443/ui'})})},timers:{setTimeout(fn){callback=fn;return 1},clearTimeout(){callback=null}},state:v=>({get:()=>v,set:x=>v=x,update:fn=>fn(v)})}
const app=Function(...Object.keys(mock),transformSync(code,{loader:'ts'}).code+';return {pair,status,buttons,act,read:()=>current,connected:()=>online,locked:()=>!!pending}')(...Object.values(mock))
const action=id=>app.act(app.buttons.get().find(x=>x.id===id))
assert.equal((await cli('status')).connected,false)
await app.pair();await wait(()=>app.connected())
assert.ok(!app.read())
const meta=await cli('mount','gateway/display.json')
const rev=String(meta.rev)
await wait(()=>app.read()?.id==='recall')
assert.equal((await cli('status')).applied.rev,meta.rev)
await cli('update','recall',rev,'1','{"pct":80,"samples":"480 / 600"}')
await wait(()=>app.read().data.pct===80)
assert.equal((await cli('status')).applied.seq,1)
await assert.rejects(cli('update','recall',rev,'1','{"pct":1}'))
fail=true;action('detail');await wait(()=>!app.locked());assert.equal(app.status.get(),'发送失败');fail=false
drop=true;action('detail');assert(app.locked());callback();assert.equal(app.status.get(),'结果未知');assert(!app.locked());drop=false
action('detail');await wait(()=>!app.locked())
const [event]=await cli('events',String(meta.cursor));assert.equal(event.action,'detail')
const detail=await cli('mount','gateway/detail.json')
await wait(()=>app.read()?.id==='recallDetail')
await assert.rejects(cli('close','recall',rev))
actual.close();await once(actual,'close')
assert.equal((await cli('status')).applied,null)
await app.pair();await wait(()=>app.read()?.id==='recallDetail')
action('hide');await wait(()=>!app.locked())
assert.equal((await cli('events',String(detail.cursor)))[0].action,'hide')
await cli('close','recallDetail',String(detail.rev));await wait(()=>!app.read())
assert.equal((await cli('status')).card,null)
console.log('PASS no voice, mount, applied, update, stale seq, send failure, timeout, retry, events, replace card, stale close, reconnect, hide')
}finally{gateway.close()}

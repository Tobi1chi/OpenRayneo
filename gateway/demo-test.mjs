import {start} from './server.mjs'
import {WebSocket} from 'ws'
import {once} from 'node:events'
import {spawn} from 'node:child_process'
import assert from 'node:assert/strict'
const g=await start("127.0.0.1",0,8769)
let child
try {
 const ws=new WebSocket(g.pair.url,{ca:g.cert})
 await once(ws,'open')
 const seen=[]
 ws.on('message',raw=>{
  const x=JSON.parse(raw)
  if (x.type==='ui.mount'){
   seen.push(x.id)
   ws.send(JSON.stringify({type:'ui.action',id:x.id,rev:x.rev,eventId:'evt'+x.rev,action:['detail','back','hide'][seen.length-1]}))
  }
 })
 ws.send(JSON.stringify({type:'hello',token:g.pair.token}))
 child=spawn('python3',['gateway/display-demo.py'],{env:{...process.env,OPENRAYNEO_KEY:g.secret},stdio:'inherit',timeout:10000})
 assert.equal((await once(child,'exit'))[0],0)
 assert.deepEqual(seen,['recall','recallDetail','recall'])
 const s=await fetch(g.endpoint+'/status',{headers:{Authorization:'Bearer '+g.secret}})
 assert.equal((await s.json()).card,null)
 console.log('PASS demo detail, back, hide')
} finally {child?.kill();g.close()}

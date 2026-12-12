// Private upstream only. Expose POST /mcp exclusively via an authenticated
// HTTPS reverse proxy bound to a single authorized user. No local task tools.
import {createServer} from 'node:http'
import {spawn} from 'node:child_process'
import {readFileSync} from 'node:fs'
import {isAbsolute, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {createInterface} from 'node:readline'
import {Subscription} from './subscription.mjs'
import {same} from './callback.mjs'

export function upstream(subscription, credential, changed=()=>{}) {
  return createServer({requestTimeout:15000,headersTimeout:10000}, async (req,res) => {
    function reply(status,value){
      res.writeHead(status,{'Content-Type':'application/json','Cache-Control':'no-store'})
      res.end(value==null?'':JSON.stringify(value))
    }
    if(req.url!=='/mcp')return reply(404)
    if(!same(req.headers.authorization,'Bearer '+credential))return reply(401)
    if(req.method!=='POST')return reply(405)
    if(req.headers.origin)return reply(403)
    if(req.headers['content-type']?.split(';')[0].trim()!=='application/json')return reply(415)
    let id=null
    try {
      let bytes=0
      const chunks=[]
      for await (const chunk of req){
        if((bytes+=chunk.length)>32768)return reply(413)
        chunks.push(chunk)
      }
      let call
      try {call=JSON.parse(Buffer.concat(chunks))} catch {return reply(400)}
      if(call?.jsonrpc!=='2.0' || typeof call.method!=='string')return reply(400)
      id=call.id ?? null
      if(id===null || call.method.startsWith('notifications/')){
        // An unactionable notification must never create or revoke a subscription.
        return reply(202)
      }
      if(!Number.isSafeInteger(id) && typeof id!=='string')return reply(400)
      const result=await subscription.rpc(call.method,call.params)
      changed()
      reply(200,{jsonrpc:'2.0',id,result})
    } catch(e) {
      const error=Number.isInteger(e.code) && e.code<0
        ? {code:e.code,message:e.message,data:e.data}
        : {code:-32603,message:'Subscription operation failed'}
      reply(200,{jsonrpc:'2.0',id,error})
    }
  })
}

export function localPublisher(exe,sub) {
  let child,stopped=false
  function update(){
    sub.expire()
    if(stopped || !sub.active){
      if(child && !child.stdin.destroyed) child.stdin.end()
      return
    }
    if(child) return
    const env={}
    for(const key of ['HOME','LOCALAPPDATA','USERPROFILE','SystemRoot','XDG_STATE_HOME','QIAO_APP_HOME','TMPDIR','TEMP','TMP'])
      if(process.env[key]) env[key]=process.env[key]
    child=spawn(exe,['app','--host','codex','events'],{env,windowsHide:true,stdio:['pipe','pipe','inherit']})
    child.once('close',()=>{child=undefined})
    child.once('error',()=>console.error('Failed to start the local Qiao event source.'))
    child.stdin.on('error',()=>{})
    const lines=createInterface({input:child.stdout})
    lines.on('line',line=>{
      let notice
      try{notice=JSON.parse(line)}catch{return}
      sub.publish(notice).then(sent=>{
        if(!sent)console.warn('Notice already sent, expired or unconfirmed. Verify the subscription and host.')
      }).catch(()=>console.error('Unable to publish a local notification.'))
    })
  }
  const timer=setInterval(update,3000)
  return {update,close(){stopped=true;clearInterval(timer);update()}}
}

if (process.argv[1] && fileURLToPath(import.meta.url)===resolve(process.argv[1])) {
  const {QIAO_EVENTS_KEY_FILE:keyFile,QIAO_EVENTS_STATE:storage,QIAO_BIN:exe,
    QIAO_EVENTS_CALLBACK_HOST:host,QIAO_EVENTS_PORT:input='8769'}=process.env
  const port=Number(input)
  if (![keyFile,storage,exe].every(p=>p && isAbsolute(p)) || !host ||
      !Number.isInteger(port) || port<1 || port>65535)
    throw new Error('Configure the gateway host and absolute paths first. See README.md.')
  const credential=readFileSync(keyFile,'utf8').trim()
  const subscription=new Subscription({host,credential,storage})
  const publisher=localPublisher(exe,subscription)
  const api=upstream(subscription,credential,publisher.update)
  api.listen(port,'127.0.0.1',publisher.update)
  for(const name of ['SIGINT','SIGTERM'])process.once(name,()=>{
    publisher.close()
    api.close()
  })
}

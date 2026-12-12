import test from 'node:test'
import assert from 'node:assert/strict'
import {createHmac,randomBytes} from 'node:crypto'
import {mkdtempSync,readFileSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {once} from 'node:events'
import {destination,publicAddress,signingKey} from './callback.mjs'
import {Subscription} from './subscription.mjs'
import {upstream,localPublisher} from './server.mjs'
import {spawn} from 'node:child_process'
import {createInterface} from 'node:readline'
import {dirname,resolve} from 'node:path'
import {setTimeout as pause} from 'node:timers/promises'

function fixture(t){
  const tmp=mkdtempSync(join(tmpdir(),'qiao-subscription-'))
  const storage=join(tmp,'encrypted')
  t.after(()=>rmSync(tmp,{recursive:true,force:true}))
  const host='callback.example.org', credential=randomBytes(32).toString('hex')
  const secret='whsec_'+randomBytes(32).toString('base64')
  const args={name:'qiao.job.ready',arguments:{},delivery:{mode:'webhook',url:'https://'+host+'/test',secret}}
  const queue=[],messages=[]
  let now=1800000000000
  function advance(ms){now+=ms}
  async function send(url,{body,headers}){
    messages.push({url,headers,payload:JSON.parse(body),body})
    return queue.shift() ?? {status:200,body}
  }
  const start=()=>new Subscription({host,credential,storage,send,now:()=>now,wait:advance})
  const notice={notice_id:randomBytes(32).toString('hex'),created_ms:now}
  const verify=()=>{
    for(const {body,headers} of messages){
      const id=headers['webhook-id'],stamp=headers['webhook-timestamp']
      const mac=createHmac('sha256',Buffer.from(secret.slice(6),'base64')).update(id+'.'+stamp+'.').update(body).digest('base64')
      assert.equal(headers['webhook-signature'],'v1,'+mac)
    }
  }
  return {storage,host,credential,secret,args,notice,advance,queue,messages,start,verify}
}

test('callback destination, address and signing checks',()=>{
  for(const addr of ['::1','::ffff:127.0.0.1','127.0.0.1','0.0.0.0','100.64.0.1','10.0.0.1',
    '172.31.3.1','169.254.169.254','192.168.0.1','192.0.2.8','224.0.0.1','203.0.113.32'])
    assert.equal(publicAddress(addr),false)
  assert.equal(publicAddress('8.8.8.8'),true)
  for(const url of ['http://callback.example.org','https://other.example.org','https://callback.example.org:333/',
    'https://user@callback.example.org','https://callback.example.org/a#x','https://127.0.0.1/'])
    assert.throws(()=>destination(url,'callback.example.org'))
  for(const secret of ['bad','whsec_aa','whsec_'+'A'.repeat(90)])assert.throws(()=>signingKey(secret))
})

test('verification, encrypted restart, re-subscribe, idempotent revoke and expiry',async t=>{
  const f=fixture(t)
  const first=f.start()
  f.queue.push({status:200,body:'{"challenge":"not-this-one"}'})
  await assert.rejects(first.rpc('events/subscribe',f.args),{code:-32015})
  assert.equal(first.active,false)
  const sub=await first.rpc('events/subscribe',f.args)
  assert.equal((await first.rpc('events/subscribe',f.args)).id,sub.id)
  assert.equal(f.messages.length,2)
  assert.ok(!readFileSync(f.storage).includes(Buffer.from(f.secret)))
  assert.ok(!readFileSync(f.storage).includes(Buffer.from(f.host)))
  const next=f.start()
  assert.equal(next.active,true)
  const alternate={...f.args,delivery:{...f.args.delivery,url:f.args.delivery.url+'2'}}
  await assert.rejects(next.rpc('events/subscribe',alternate))
  await next.rpc('events/unsubscribe',alternate)
  assert.equal(next.active,true)
  await next.rpc('events/unsubscribe',f.args)
  await next.rpc('events/unsubscribe',f.args)
  assert.equal(f.start().active,false)
  await next.rpc('events/subscribe',{...f.args,ttlMs:200})
  f.advance(201)
  assert.equal(await next.publish(f.notice),false)
  next.expire()
  assert.equal(f.start().active,false)
  f.verify()
})

test('a verified refresh signs with both keys only during the rotation window',async t=>{
  const f=fixture(t), sub=f.start()
  const original=await sub.rpc('events/subscribe',f.args)
  const replacement='whsec_'+randomBytes(32).toString('base64')
  const renewal={...f.args,delivery:{...f.args.delivery,secret:replacement}}
  assert.equal((await sub.rpc('events/subscribe',renewal)).id,original.id)
  const next=f.start()
  assert.equal(await next.publish(f.notice),true)
  const {headers,body}=f.messages.at(-1)
  const expected=[replacement,f.secret].map(secret=>'v1,'+createHmac('sha256',Buffer.from(secret.slice(6),'base64'))
    .update(headers['webhook-id']+'.'+headers['webhook-timestamp']+'.').update(body).digest('base64'))
  assert.deepEqual(headers['webhook-signature'].split(' '),expected)
  f.advance(60001)
  next.expire()
  assert.equal(await next.publish({...f.notice,notice_id:randomBytes(32).toString('hex')}),true)
  assert.equal(f.messages.at(-1).headers['webhook-signature'].split(' ').length,1)
})

test('signed notices are opaque and deduplicated across retries and restart',async t=>{
  const f=fixture(t), sub=f.start()
  const response=await sub.rpc('events/subscribe',f.args)
  f.queue.push({status:503},{status:429},{status:202})
  const sent=await Promise.all([sub.publish({...f.notice,task:'private',ticket:'private',token:'private'}),sub.publish(f.notice)])
  assert.deepEqual(sent,[true,false])
  assert.equal(f.messages.length,4)
  const deliveries=f.messages.slice(1)
  for (const {headers,payload} of deliveries) {
    assert.equal(headers['X-MCP-Subscription-Id'],response.id)
    assert.equal(headers['webhook-id'],payload.eventId)
    assert.equal(payload.eventId,'evt_'+f.notice.notice_id)
    assert.deepEqual(payload.data,{notice_id:f.notice.notice_id})
    assert.ok(!JSON.stringify(payload).includes('private'))
  }
  assert.equal(new Set(deliveries.map(d=>d.headers['webhook-signature'])).size,3)
  assert.equal(await f.start().publish(f.notice),false)
  assert.equal(f.messages.length,4)
  f.verify()
})

test('never follow redirects or retry a rejected or cancelled delivery',async t=>{
  for(const status of [301,403,410,413]){
    const f=fixture(t),sub=f.start()
    await sub.rpc('events/subscribe',f.args)
    f.queue.push({status})
    assert.equal(await sub.publish(f.notice),false)
    assert.equal(f.messages.length,2)
    assert.equal(sub.active,status!==410)
  }
})

test('loopback HTTP authentication, event discovery and tool isolation',async t=>{
  const f=fixture(t), sub=f.start()
  const api=upstream(sub,f.credential)
  api.listen(0,'127.0.0.1')
  await once(api,'listening')
  t.after(()=>api.close())
  function rpc(method,params,headers={},id=1){
    return fetch('http://127.0.0.1:'+api.address().port+'/mcp',{method:'POST',
      headers:{Authorization:'Bearer '+f.credential,'Content-Type':'application/json',...headers},
      body:JSON.stringify({jsonrpc:'2.0',id,method,params})})
  }
  assert.equal((await rpc('events/list',{},{Authorization:'Bearer x'})).status,401)
  assert.equal((await rpc('events/list',{},{Origin:'https://example.org'})).status,403)
  assert.equal((await rpc('events/subscribe',f.args,{},null)).status,202)
  assert.equal(sub.active,false)
  const result=async (...args)=>(await (await rpc(...args)).json()).result
  assert.deepEqual((await result('initialize',{})).capabilities.events,{})
  assert.equal((await result('events/list')).events[0].name,f.args.name)
  assert.deepEqual((await result('tools/list')).tools.map(x=>x.name),['qiao_subscription_status'])
  assert.equal((await result('events/subscribe',f.args)).truncated,false)
  assert.equal(sub.active,true)
  await result('events/unsubscribe',f.args)
  assert.equal(sub.active,false)
})

test('Qiao app -> publisher -> signed notice -> local MCP -> original process',
  {skip:!process.env.QIAO_TEST_BIN,timeout:18000}, async t=>{
  const f=fixture(t), exe=resolve(process.env.QIAO_TEST_BIN)
  // Both Rust processes and the publisher see only our temporary test queue.
  const home=process.env.QIAO_APP_HOME
  process.env.QIAO_APP_HOME=dirname(f.storage)
  const sub=f.start()
  sub.now=Date.now
  await sub.rpc('events/subscribe',f.args)
  const pub=localPublisher(exe,sub)
  const processes=[]
  const start=arg=>{
    const child=spawn(exe,['app','--host','codex',arg],{windowsHide:true,stdio:['pipe','pipe','inherit']})
    processes.push(child)
    return child
  }
  t.after(async ()=>{
    pub.close()
    for(const child of processes)if(child.exitCode===null)child.kill()
    if(home===undefined)delete process.env.QIAO_APP_HOME
    else process.env.QIAO_APP_HOME=home
    await pause(700)
  })
  pub.update()
  const mcp=start('mcp')
  const replies=createInterface({input:mcp.stdout})[Symbol.asyncIterator]()
  let n=0
  const rpc=async(method,params)=>{
    mcp.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++n,method,params})+'\n')
    const row=JSON.parse((await replies.next()).value)
    assert.equal(row.id,n)
    assert.ok(!row.error)
    return row.result
  }
  await rpc('initialize',{protocolVersion:'2025-06-18',capabilities:{},clientInfo:{name:'local-test',version:'1'}})
  mcp.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
  const call=async(name,args)=>(await rpc('tools/call',{name,arguments:args})).structuredContent
  const probe=start('probe')
  let answer=''
  probe.stdout.on('data',bytes=>{answer+=bytes})
  const exit=once(probe,'close')
  for(let i=0;i<100 && f.messages.length===1;i++)await pause(75)
  assert.equal(f.messages.length,2)
  f.verify()
  const {notice_id}=f.messages[1].payload.data
  assert.equal((await call('wait_for_job',{notice_id:'0'.repeat(64)})).ticket,null)
  const {ticket}=await call('wait_for_job',{notice_id})
  assert.equal(ticket.length,32)
  const {task,token}=await call('claim_job',{ticket})
  const result=task.instruction.match(/exactly ([a-f0-9]+) /)[1]
  assert.equal((await call('finish_job',{ticket,token,result})).status,'received')
  assert.equal((await exit)[0],0)
  assert.equal(JSON.parse(answer).ok,true)
  assert.equal((await call('wait_for_job',{notice_id})).ticket,null)
  mcp.stdin.end()
  await sub.rpc('events/unsubscribe',f.args)
  pub.update()
})

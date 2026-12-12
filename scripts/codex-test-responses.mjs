// A deterministic, loopback-only Responses fixture for test-codex-host.
// Only Qiao's three fixed tool calls are generated. No external model, UI,
// shell commands, credentials, or tool results are logged or forwarded.
import {createServer} from 'node:http'
import {once} from 'node:events'
import {appendFileSync} from 'node:fs'
import {createHmac,randomBytes} from 'node:crypto'
import assert from 'node:assert/strict'
import {Subscription} from '../plugins/qiao-events/subscription.mjs'

// Stand in for the receiver, leaving the real subscription, signing and
// retry logic in the path. The injected callback never opens a socket.
export async function testNotice(notice, storage) {
  const key=randomBytes(32)
  const host='callback.example.org'
  const url='https://'+host+'/offline-test'
  const delivery={mode:'webhook',url,secret:'whsec_'+key.toString('base64')}
  const params={name:'qiao.job.ready',arguments:{},delivery}
  const events=[]
  const sub=new Subscription({host,storage,credential:randomBytes(32).toString('hex'),
    async send(target,{headers,body}) {
      const id=headers['webhook-id']
      const mac=createHmac('sha256',key).update(id+'.'+headers['webhook-timestamp']+'.').update(body).digest('base64')
      if(target!==url || headers['webhook-signature']!=='v1,'+mac) return {status:403}
      const event=JSON.parse(body)
      if(event.type==='verification') return {status:200,body:JSON.stringify({challenge:event.challenge})}
      if(id!==event.eventId || event.name!==params.name) return {status:400}
      events.push(event.data)
      return {status:202}
    }})
  await sub.rpc('events/subscribe',params)
  assert.equal(await sub.publish(notice),true)
  assert.equal(await sub.publish(notice),false)
  await sub.rpc('events/unsubscribe',params)
  assert.equal(events.length,1)
  assert.deepEqual(Object.keys(events[0]),['notice_id'])
  assert.ok(events[0].notice_id===notice.notice_id,'event did not match the local notice')
  return events[0].notice_id
}

export async function testResponses(mode, configFile) {
  const allowed = {default:[], claim:['claim_job'], both:['claim_job','finish_job']}[mode]
  const blocked = {default:'claim_job', claim:'finish_job', both:null}[mode]
  const expected = ['wait_for_job','claim_job','finish_job']
  const requested = []
  let namespace, ticket, failure
  function message(text) {
    return {type:'message',role:'assistant',id:'msg_end',status:'completed',
      content:[{type:'output_text',text,annotations:[]}]}
  }
  function response(body) {
    const invoke = input=>{
      const name = expected[requested.length]
      assert.ok(name && namespace.tools.some(tool=>tool.name===name),'missing Qiao tool')
      requested.push(name)
      return {type:'function_call',namespace:namespace.name,name,arguments:JSON.stringify(input),
        call_id:'call_'+name,id:'fc_'+name,status:'completed'}
    }
    if (!requested.length) {
      namespace=body.tools.find(t=>t.type==='namespace' && t.name==='mcp__qiao_desktop')
      assert.ok(namespace,'Qiao namespace not advertised to the model')
      const notice_id=JSON.stringify(body.input).match(/test-notice=([0-9a-f]{64})/)?.[1]
      assert.ok(notice_id,'test event missing')
      return invoke({wait_seconds:0,notice_id})
    }
    const output=body.input.findLast(item=>item.type==='function_call_output')?.output
    assert.ok(output,'no function result from Codex')
    const text=typeof output==='string'?output:output.map(item=>item.text).join('\n')
    if (requested.at(-1)===blocked) {
      assert.ok(!text.includes('"token"') && !text.includes('"received"'),'unexpected approval')
      return message('Approval required.')
    }
    if (requested.length===1) {
      ticket=text.match(/"ticket"\s*:\s*"([0-9a-f]{32})"/)?.[1]
      assert.ok(ticket,'no Qiao ticket from the matching notice')
      return invoke({ticket})
    }
    if (requested.length===2) {
      const token=text.match(/"token"\s*:\s*"([0-9a-f]{64})"/)?.[1]
      const result=text.match(/exactly ([0-9a-f]{16}) /)?.[1]
      assert.ok(token && result,'Qiao challenge missing')
      return invoke({ticket,token,result})
    }
    assert.ok(text.includes('"received"'),'no delivery acknowledgment')
    return message('Local challenge complete.')
  }
  const server=createServer({requestTimeout:10000}, async (req,res)=>{
    if (req.url!=='/v1/responses' || req.method!=='POST') return res.writeHead(404).end()
    try {
      assert.ok(!req.headers.authorization,'test provider received authorization')
      const chunks=[]
      let bytes=0
      for await (const chunk of req) {
        assert.ok((bytes+=chunk.length)<4*1024*1024,'unexpected fixture request size')
        chunks.push(chunk)
      }
      const body=JSON.parse(Buffer.concat(chunks))
      const item=response(body)
      res.writeHead(200,{'content-type':'text/event-stream','cache-control':'no-store'})
      let sequence_number=0
      const emit=(type,data)=>res.write('event: '+type+'\ndata: '+JSON.stringify({type,sequence_number:sequence_number++,...data})+'\n\n')
      const base={id:'resp_'+requested.length+'_'+item.type,object:'response',created_at:Math.floor(Date.now()/1000),model:body.model}
      emit('response.created',{response:{...base,status:'in_progress',output:[]}})
      const empty=item.type==='message'?{content:[]}:{arguments:''}
      emit('response.output_item.added',{output_index:0,item:{...item,status:'in_progress',...empty}})
      if (item.type==='message') emit('response.output_text.delta',{output_index:0,content_index:0,item_id:item.id,delta:item.content[0].text})
      emit('response.output_item.done',{output_index:0,item})
      emit('response.completed',{response:{...base,status:'completed',output:[item],usage:{input_tokens:1,output_tokens:1,total_tokens:2}}})
      res.end()
    } catch(e) {
      failure=e.code==='ERR_ASSERTION'?e.message:'invalid local fixture request'
      res.writeHead(400).end('test fixture failure')
    }
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  const close=()=>{server.closeAllConnections();server.close()}
  try {
    appendFileSync(configFile,'\n[model_providers.qiao_fixture]\nname="Qiao local test fixture"\nwire_api="responses"\nbase_url="http://127.0.0.1:'+server.address().port+'/v1"\nrequires_openai_auth=false\nrequest_max_retries=0\nstream_max_retries=0\n')
  } catch(error) {close(); throw error}
  return {
    close, blocked,
    // These settings exist on the isolated test process only. Never change
    // the host's approval policy or configure any unrelated tool.
    args:['-c','model_provider="qiao_fixture"',...allowed.flatMap(name=>['-c','mcp_servers.qiao_desktop.tools.'+name+'.approval_mode="approve"'])],
    verify(approvals) {
      assert.ok(!failure,failure)
      assert.deepEqual(requested,blocked?expected.slice(0,expected.indexOf(blocked)+1):expected)
      assert.deepEqual(approvals,blocked?[blocked]:[])
    },
    lastTool:()=>requested.at(-1)
  }
}

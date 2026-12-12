// Exercise Qiao through the installed Codex app-server MCP client. Optional
// turns use only an isolated loopback fixture, never a cloud provider.
import {execFileSync, spawn} from 'node:child_process'
import {mkdtempSync, mkdirSync, rmSync, readdirSync, lstatSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {resolve, join, isAbsolute, dirname, basename} from 'node:path'
import {createInterface} from 'node:readline'
import {once} from 'node:events'
import {testNotice,testResponses} from './codex-test-responses.mjs'
import assert from 'node:assert/strict'

const [helper, codex, mode] = process.argv.slice(2)
if (!helper || !codex || !isAbsolute(helper) || !isAbsolute(codex) ||
    ![undefined, 'default', 'claim', 'both'].includes(mode))
  throw new Error('Usage: node scripts/test-codex-host.mjs <absolute qiao> <absolute codex> [default|claim|both]')
const root = mkdtempSync(join(tmpdir(), 'qiao-codex-test-'))
const home = join(root, 'isolated profile')
const queue = join(root, 'private queue')
const workspace = join(root, 'empty workspace')
const temp = join(root, 'process temp')
let fixture
const approvals = []
const env = {}
for (const name of ['PATH','SystemRoot','WINDIR','COMSPEC','PATHEXT','LANG','LC_ALL','OS','PROCESSOR_ARCHITECTURE'])
  if (process.env[name]) env[name] = process.env[name]
Object.assign(env, {
  HOME:root, USERPROFILE:root, LOCALAPPDATA:root, APPDATA:root, TMP:temp, TEMP:temp, TMPDIR:temp,
  CODEX_HOME:home, QIAO_APP_HOME:queue, XDG_CONFIG_HOME:root, XDG_STATE_HOME:root,
  HTTP_PROXY:'http://127.0.0.1:9', HTTPS_PROXY:'http://127.0.0.1:9', NO_PROXY:'localhost,127.0.0.1'
})
const opts = {cwd:workspace, env, windowsHide:true}
const args = ['app','--host','codex','--state-dir',queue]
const run = (...extra) => JSON.parse(execFileSync(helper, [...args,...extra], {...opts, encoding:'utf8', timeout:10000}))
const children = []
function start(exe, args) {
  const p = spawn(exe, args, {...opts, stdio:['pipe','pipe','pipe']})
  p.stderr.resume()
  p.stdin.on('error',()=>{})
  p.done = once(p,'close').then(([code])=>code)
  children.push(p)
  return p
}
function client(server) {
  let seq = 0
  const reader = createInterface({input:server.stdout})[Symbol.asyncIterator]()
  const write = json => server.stdin.write(JSON.stringify(json)+'\n')
  return async (method,params={}) => {
    const id = ++seq
    if(method!=='awaitTurn') write({id,method,params})
    for (;;) {
      const line = await reader.next()
      if (line.done) throw new Error('Codex stopped during '+method)
      const reply = JSON.parse(line.value)
      if (reply.method) {
        if (reply.method==='turn/completed' && method==='awaitTurn') return reply.params.turn
        if (reply.method==='mcpServer/elicitation/request') approvals.push(fixture?.lastTool())
        if (reply.id != null) write({id:reply.id,error:{code:-32601,message:'No interactive actions in this test'}})
        continue
      }
      assert.equal(reply.id,id)
      if (reply.error) throw new Error(method+': '+String(reply.error.message).replace(/[a-f0-9]{32,}/gi,'[redacted]').slice(0,300))
      if (method==='initialize') write({method:'initialized',params:{}})
      return reply.result
    }
  }
}

const deadline = setTimeout(()=>{
  console.error('Timed out waiting for the test runtime')
  for(const child of children) if (child.exitCode===null) child.kill()
},45000)
try {
  mkdirSync(home)
  mkdirSync(workspace)
  mkdirSync(temp)
  const setup = run('setup','--config-dir',home,'--write')
  assert.deepEqual(setup.changed,[join(home,'config.toml')])
  if(mode) fixture=await testResponses(mode,join(home,'config.toml'))
  const server = start(codex,['app-server','--listen','stdio://',...(fixture?.args??[])])
  const rpc = client(server)
  await rpc('initialize',{clientInfo:{name:'qiao_local_test',version:'1.0'},
    capabilities:{experimentalApi:true,explicitGatewayOauth:true}})
  console.log('OK  isolated Codex app-server initialized')
  const options = fixture?{modelProvider:'qiao_fixture',model:'gpt-5.4'}:{}
  const {thread,modelProvider} = await rpc('thread/start',{ephemeral:true,cwd:workspace,sandbox:'read-only',...options})
  if(fixture) assert.equal(modelProvider,'qiao_fixture','no turn unless using the local fixture')
  const threadId = thread.id
  const {data} = await rpc('mcpServerStatus/list',{threadId,serverName:'qiao_desktop'})
  const service = data.find(item=>item.name==='qiao_desktop')
  assert.ok(service,'missing Qiao MCP registration')
  assert.ok(!service.toolsError,'Codex could not list the Qiao tools: '+String(service.toolsError).replace(/[a-f0-9]{32,}/gi,'[redacted]').slice(0,420))
  assert.deepEqual(Object.keys(service.tools).sort(),['claim_job','finish_job','job_status','wait_for_job'])
  console.log('OK  Codex discovered exactly four local Qiao tools')
  const call = async (tool, input, error=false)=>{
    const result = await rpc('mcpServer/tool/call',{threadId,server:'qiao_desktop',tool,arguments:input})
    assert.equal(Boolean(result.isError),error,'unexpected tool result for '+tool)
    return result.structuredContent
  }
  assert.equal((await call('wait_for_job',{wait_seconds:0})).ticket,null)
  const notices = start(helper,[...args,'events'])
  const lines = createInterface({input:notices.stdout})[Symbol.asyncIterator]()
  const probe = start(helper,[...args,'probe','--timeout-secs',fixture?.blocked?'6':'20'])
  let result = ''
  probe.stdout.on('data',chunk=>{result+=chunk})
  const notification = JSON.parse((await lines.next()).value)
  assert.deepEqual(Object.keys(notification).sort(),['created_ms','notice_id'])
  const {notice_id} = notification
  assert.match(notice_id,/^[a-f0-9]{64}$/)
  assert.equal((await call('wait_for_job',{notice_id:'0'.repeat(64)})).ticket,null)
  if (fixture) {
    const verified=await testNotice(notification,join(root,'subscription'))
    console.log('OK  signed callback verified and duplicated event suppressed before the simulated trigger')
    await rpc('turn/start',{threadId,input:[{type:'text',text:'Qiao offline test-notice='+verified}]})
    const turn = await rpc('awaitTurn')
    fixture.verify(approvals)
    assert.equal(turn.status,'completed')
    const code = await probe.done
    if(fixture.blocked) {
      assert.equal(code,1)
      assert.equal(result,'')
      console.log('OK  approval required for '+fixture.blocked+', no receipt accepted')
    } else {
      assert.equal(code,0)
      assert.equal(JSON.parse(result).ok,true)
      console.log('OK  installed Codex runtime called wait_for_job, claim_job, finish_job without approval prompts')
    }
  } else {
    const {ticket} = await call('wait_for_job',{notice_id})
    assert.ok(/^[a-f0-9]{32}$/.test(ticket),'matching notice did not select a ticket')
    const {token, task} = await call('claim_job',{ticket})
    assert.ok(token && !task.edit && !task.require_browser && !task.require_computer_use)
    await call('claim_job',{ticket},true)
    assert.equal((await call('job_status',{ticket,token})).status,'claimed')
    console.log('OK  exact notice matched, unrelated notice ignored, duplicate claim rejected')
    const challenge = task.instruction.match(/exactly ([a-f0-9]+) /)?.[1]
    assert.ok(challenge)
    const receipt = {ticket,token,result:challenge}
    assert.equal((await call('finish_job',receipt)).status,'received')
    assert.equal(await probe.done,0)
    assert.equal(JSON.parse(result).ok,true)
    assert.equal((await call('finish_job',receipt)).status,'received')
    await call('finish_job',{...receipt,result:'different'},true)
    assert.equal((await call('wait_for_job',{notice_id})).ticket,null)
    console.log('OK  Qiao verified the challenge, accepted a duplicate delivery and rejected a conflict')
  }
  assert.equal(readdirSync(join(queue,'codex')).filter(f=>/\.(job|owner|request|reply)$/.test(f)).length,0)
  assert.deepEqual(readdirSync(workspace),[])
  notices.stdin.end()
  assert.equal(await notices.done,0)
  server.stdin.end()
  assert.equal(await server.done,0)
  assert.deepEqual(run('setup','--config-dir',home,'--remove').changed,[join(home,'config.toml')])
  assert.equal(run('status').ready,false)
  console.log('OK  isolated integration stopped and no pending jobs remain')
} finally {
  clearTimeout(deadline)
  fixture?.close()
  for(const child of children.reverse()) {
    if(child.exitCode===null) child.stdin.end()
    const grace = setTimeout(()=>child.kill(),2500)
    await child.done.catch(()=>{})
    clearTimeout(grace)
  }
  assert.ok(dirname(resolve(root))===resolve(tmpdir()) && /^qiao-codex-test-[a-z0-9]{6}$/i.test(basename(root))
    && lstatSync(root).isDirectory(),'unexpected test directory')
  rmSync(root,{recursive:true,force:true,maxRetries:3,retryDelay:150})
}

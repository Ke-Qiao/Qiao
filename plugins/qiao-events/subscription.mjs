// One instance is bound to one authenticated user, one machine, one subscription.
// The upstream auth gateway replaces the user's OAuth token with a private
// machine credential. That high-entropy credential also protects the state file.
import {createCipheriv, createDecipheriv, createHash, randomBytes} from 'node:crypto'
import {existsSync, readFileSync, renameSync, writeFileSync} from 'node:fs'
import {setTimeout as pause} from 'node:timers/promises'
import {destination, post, same, signed, signingKey} from './callback.mjs'

const NAME = 'qiao.job.ready'
const schema = {
  name:NAME, description:'A task for the connected computer is ready in the private Qiao queue.',
  delivery:['webhook'],
  inputSchema:{type:'object', properties:{}, additionalProperties:false},
  payloadSchema:{type:'object',properties:{notice_id:{type:'string',pattern:'^[a-f0-9]{64}$'}},
    required:['notice_id'],additionalProperties:false}
}
const digest = input => createHash('sha256').update(input).digest()
const ok = status => status >= 200 && status < 300
const day = 86400000
const random = () => randomBytes(24).toString('hex')
export const rpcError = (code, message, data) => Object.assign(new Error(message),{code,data})
const invalid = () => rpcError(-32602,'Invalid event parameters')

export class Subscription {
  #state
  #key
  #busy = false
  #inFlight = new Set()
  constructor({host,credential,storage,send=post,now=Date.now,wait=pause}) {
    this.host=host
    this.storage=storage
    this.send=send
    this.now=now
    this.wait=wait
    if (!/^[a-f0-9]{64}$/.test(credential)) throw new Error('Use a random 32-byte hex gateway credential')
    this.#key=digest('qiao/event-storage/v1/'+credential)
    if (existsSync(storage)) {
      const encrypted=readFileSync(storage)
      const decipher=createDecipheriv('aes-256-gcm',this.#key,encrypted.subarray(0,12))
      decipher.setAuthTag(encrypted.subarray(12,28))
      this.#state=JSON.parse(Buffer.concat([decipher.update(encrypted.subarray(28)),decipher.final()]))
      if(this.#state) destination(this.#state.url,host)
    }
  }
  #save(value) {
    const nonce=randomBytes(12)
    const cipher=createCipheriv('aes-256-gcm',this.#key,nonce)
    const encrypted=Buffer.concat([cipher.update(JSON.stringify(value)),cipher.final()])
    const file=this.storage+'.'+random()
    writeFileSync(file,Buffer.concat([nonce,cipher.getAuthTag(),encrypted]),{mode:0o600,flag:'wx',flush:true})
    renameSync(file,this.storage)
    this.#state=value
  }
  get active() {return Boolean(this.#state && this.#state.expires > this.now())}
  expire() {
    if(this.#state && !this.active) this.#save(null)
    else if(this.#state?.rotation?.until<=this.now()) this.#save({...this.#state,rotation:undefined})
  }
  async rpc(method, params={}) {
    switch (method) {
      case 'initialize':
        return {protocolVersion:['2025-03-26','2025-06-18','2025-11-25'].includes(params.protocolVersion)
            ? params.protocolVersion : '2025-03-26',
          capabilities:{events:{},tools:{}},serverInfo:{name:'qiao-events',version:'1.0.0'}}
      case 'ping': case 'notifications/initialized': return {}
      case 'tools/list': return {tools:[{name:'qiao_subscription_status',description:'Check if the Qiao notification subscription is active.',
        inputSchema:schema.inputSchema, annotations:{readOnlyHint:true,openWorldHint:false}}]}
      case 'tools/call':
        if(params.name!=='qiao_subscription_status') throw invalid()
        return {content:[{type:'text', text:this.active?'subscribed':'inactive'}]}
      case 'events/list': return {events:[schema]}
      case 'events/subscribe': case 'events/unsubscribe': break
      default: throw rpcError(-32601, 'Method not found')
    }
    if(this.#busy) throw rpcError(-32000,'Retry after the pending subscription update')
    const args=params.arguments ?? {}
    if(params.name!==NAME || typeof args!=='object' || Array.isArray(args) || Object.keys(args).length ||
        params.delivery?.mode!=='webhook' || params.cursor!=null) throw invalid()
    const {url,secret}=params.delivery
    try {destination(url,this.host)} catch {throw invalid()}
    // Empty arguments are the sole authorized filter. The key is principal-specific.
    const id='sub_'+digest(JSON.stringify([this.#key.toString('hex'),url,NAME,{}])).toString('hex')
    if(method==='events/unsubscribe'){
      if(this.#state?.id===id) this.#save(null)
      return {}
    }
    const ttl=params.ttlMs ?? day
    if(!Number.isSafeInteger(ttl)||ttl<1) throw invalid()
    try {signingKey(secret)} catch {throw invalid()}
    if(this.active && this.#state.id!==id) throw rpcError(-32000,'One destination per user. Unsubscribe the current destination first.')
    this.#busy=true
    try {
      let verified=this.#state?.verified
      if(!this.active || this.#state.secret!==secret || this.now()-verified>=300000){
        const challenge=random()
        let passed=false
        try {
          const response=await this.send(url,signed({id,secret},'verify_'+random(),{type:'verification',challenge},this.now()),this.host)
          passed=ok(response.status) && same(JSON.parse(response.body)?.challenge,challenge)
        } catch { /* Never echo URL, request, callback body, or secret. */ }
        if(!passed) throw rpcError(-32015,'CallbackEndpointError',{reason:'challenge_failed'})
        verified=this.now()
      }
      const expires=this.now()+Math.min(day,ttl)
      const delivered=this.active?this.#state.delivered:[]
      // During a refresh the receiver may still use its previous verification key.
      let rotation
      if(this.active && this.#state.secret!==secret) rotation={secret:this.#state.secret,until:this.now()+60000}
      else if(this.active && this.#state.rotation?.until>this.now()) rotation=this.#state.rotation
      this.#save({id,url,secret,expires,verified,delivered,rotation})
      return {id,refreshBefore:new Date(expires).toISOString(),cursor:null,truncated:false}
    } finally {this.#busy=false}
  }

  async publish(notice) {
    const key=notice?.notice_id, created=notice?.created_ms
    if(typeof key!=='string' || !/^[a-f0-9]{64}$/.test(key) || !Number.isSafeInteger(created))
      throw new Error('Invalid local notice')
    if(!this.active || this.#inFlight.has(key) || this.#state.delivered.includes(key)) return false
    this.#inFlight.add(key)
    const subId=this.#state.id
    const event={eventId:'evt_'+key,name:NAME,timestamp:new Date(created).toISOString(),data:{notice_id:key},cursor:null}
    try {
      for(let attempt=0;attempt<4;attempt++){
        if(attempt) await this.wait(1000 * 2**(attempt-1))
        if(!this.active || this.#state.id!==subId || this.now()-created>=900000) return false
        const sub=this.#state
        let status
        try {({status}=await this.send(sub.url,signed(sub,event.eventId,event,this.now()),this.host))}
        catch {continue}
        if(!this.active || this.#state.id!==subId) return false
        if(ok(status)) {
          this.#save({...this.#state, delivered:[...this.#state.delivered.slice(-1023),key]})
          return true
        }
        if(status===410 && sub.secret===this.#state.secret) this.#save(null)
        if(status!==408 && status!==429 && status<500) return false
      }
      return false
    } finally {this.#inFlight.delete(key)}
  }
}

// The public callback is always selected by the authenticated MCP subscriber.
// Pin both its operator-approved host name and a validated public IPv4 address.
// This transport deliberately has no redirects, proxy, or IPv6 fallback.
import { createHmac, timingSafeEqual } from 'node:crypto'
import { resolve4 } from 'node:dns/promises'
import https from 'node:https'
import { isIPv4, isIP } from 'node:net'

export function same(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string') return false
  const x = Buffer.from(a), y = Buffer.from(b)
  return x.length === y.length && timingSafeEqual(x, y)
}

export function publicAddress(ip) {
  if (!isIPv4(ip)) return false
  const [a, b, c] = ip.split('.').map(Number)
  if (a === 0 || a === 10 || a === 127 || a >= 224) return false
  if (a === 100 && b >= 64 && b <= 127) return false
  if (a === 169 && b === 254 || a === 172 && b >= 16 && b <= 31) return false
  if (a === 192 && (b === 168 || b === 0 && (c === 0 || c === 2) || b === 88 && c === 99)) return false
  if (a === 198 && (b === 18 || b === 19 || b === 51 && c === 100)) return false
  return !(a === 203 && b === 0 && c === 113)
}

export function destination(value, allowedHost) {
  if (typeof value !== 'string' || value.length > 4096 || value.includes('#')) throw new Error('invalid_url')
  const u = new URL(value)
  if (u.protocol !== 'https:' || u.port || u.username || u.password ||
      u.hostname !== allowedHost || isIP(u.hostname) || !/^[a-z0-9.-]+\.[a-z]+$/.test(u.hostname))
    throw new Error('invalid_url')
  return u
}

export function signingKey(secret) {
  if (typeof secret !== 'string' || !/^whsec_[A-Za-z0-9+/]{32,86}={0,2}$/.test(secret))
    throw new Error('invalid_secret')
  const key = Buffer.from(secret.slice(6), 'base64')
  if (key.length < 24 || key.length > 64 || key.toString('base64') !== secret.slice(6))
    throw new Error('invalid_secret')
  return key
}

export function signed(sub, id, payload, now) {
  const body = Buffer.from(JSON.stringify(payload))
  const stamp = String(Math.floor(now / 1000))
  const signature = secret => 'v1,'+createHmac('sha256', signingKey(secret))
    .update(id+'.'+stamp+'.').update(body).digest('base64')
  const signatures = [signature(sub.secret)]
  if (sub.rotation?.until > now) signatures.push(signature(sub.rotation.secret))
  return {body, headers: {
    'Content-Type': 'application/json', 'Content-Length': body.length,
    'webhook-id': id, 'webhook-timestamp': stamp,
    'webhook-signature': signatures.join(' '), 'X-MCP-Subscription-Id': sub.id
  }}
}

export async function post(url, request, allowedHost) {
  const u = destination(url, allowedHost)
  const signal = AbortSignal.timeout(10000)
  const addresses = await Promise.race([resolve4(u.hostname), new Promise((_, reject) =>
    signal.addEventListener('abort', () => reject(new Error('timeout')), {once:true}))])
  if (!addresses.length || !addresses.every(publicAddress)) throw new Error('invalid_address')
  return new Promise((resolve, reject) => {
    const stream = https.request({
      method: 'POST', agent: false, hostname: addresses[0], servername: u.hostname,
      path: u.pathname+u.search, headers: {...request.headers, Host:u.hostname},
      rejectUnauthorized:true, signal
    }, response => {
      const chunks = []
      let bytes = 0
      response.on('error', reject)
      response.on('data', chunk => {
        if ((bytes += chunk.length) > 16384) response.destroy(new Error('response_too_large'))
        else chunks.push(chunk)
      })
      response.on('end', () => resolve({status:response.statusCode, body:Buffer.concat(chunks).toString('utf8')}))
    })
    stream.on('error', reject)
    stream.end(request.body)
  })
}

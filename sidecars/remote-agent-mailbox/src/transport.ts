import http from 'node:http'
import https from 'node:https'
import dns from 'node:dns/promises'
import ipaddr from 'ipaddr.js'
import { createLocalJWKSet, decodeJwt, errors, jwtVerify } from 'jose'
import type { Config } from './config.js'
import { demand, httpsUrl, timeout } from './config.js'

export interface Response {
  status: number
  body: string
}
export interface Keys {
  get(id: string): Promise<string | undefined | null>
  set(id: string, value: string): Promise<unknown>
  remove(id: string): Promise<unknown>
}
export interface Hooks {
  now(): number
  introspect(bearer: string): Promise<Record<string, unknown>>
  callback(url: string, body: string, headers: Record<string, string>, ms: number, readBody: boolean): Promise<Response>
  secrets: Keys
}

export async function bytes(input: http.IncomingMessage, max: number) {
  let size = 0
  const chunks: Buffer[] = []
  for await (const chunk of input) {
    size += chunk.length
    demand(size <= max)
    chunks.push(chunk)
  }
  return new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks))
}

function request(
  secure: boolean,
  options: https.RequestOptions,
  body: string | undefined,
  signal: AbortSignal,
  readBody = false,
): Promise<Response> {
  return new Promise((resolve, reject) => {
    const req = (secure ? https : http).request(
      { ...options, method: body === undefined ? 'GET' : 'POST', agent: false, signal },
      async (res) => {
        const status = res.statusCode ?? 0
        if (!readBody) {
          resolve({ status, body: '' })
          res.destroy()
          return
        }
        try {
          resolve({ status, body: await bytes(res, 64 * 1024) })
        } catch {
          reject(new Error('response unavailable'))
        }
      },
    )
    req.on('error', () => reject(new Error('transport unavailable')))
    req.end(body)
  })
}

export function publicAddress(address: string) {
  const ip = ipaddr.parse(address)
  return ip.range() === 'unicast' && (ip.kind() === 'ipv4' || (ip.toByteArray()[0] & 0xe0) === 0x20)
}

export function callbackUrl(raw: string, origin: string) {
  const u = httpsUrl(raw)
  demand(u.origin === origin && u.href.length <= 4096)
  return u
}

export async function callbackPost(url: URL, body: string, headers: Record<string, string>, ms: number, readBody = false) {
  const signal = AbortSignal.timeout(ms)
  const addresses = await new Promise<{ address: string; family: number }[]>((resolve, reject) => {
    const abort = () => reject(new Error('resolution timeout'))
    signal.addEventListener('abort', abort, { once: true })
    dns
      .lookup(url.hostname, { all: true })
      .then(resolve, reject)
      .finally(() => signal.removeEventListener('abort', abort))
  })
  demand(addresses.length && addresses.every((a) => publicAddress(a.address)))
  signal.throwIfAborted()
  return request(
    true,
    {
      hostname: addresses[0].address,
      port: url.port || 443,
      servername: url.hostname,
      path: url.pathname + url.search,
      headers: { ...headers, host: url.host },
    },
    body,
    signal,
    readBody,
  )
}

export function replyPost(cfg: Config, body: string, ms: number, path: '/replies' | '/publish' | '/capabilities' | '/work' = '/replies', pickup?: Config['pulls'][number]) {
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  const credential = path === '/work' ? cfg.work?.token : pickup ? pickup.publishToken : cfg.publishToken
  if (path !== '/replies' && credential) headers.authorization = 'Bearer ' + credential
  return request(
    false,
    {
      hostname: cfg.replies.address,
      port: cfg.replies.port,
      path,
      headers,
    },
    body,
    AbortSignal.timeout(ms),
    path === '/capabilities' || path === '/work',
  )
}

export async function contract(cfg: Config, pickup?: Config['pulls'][number]) {
  try {
    const r = await replyPost(cfg, JSON.stringify({ service: pickup?.service }), 1000, '/capabilities', pickup)
    const data = r.status === 200 && JSON.parse(r.body)
    if (data?.max_utf16 === 8000)
      return { maxLength: 8000, publish: (pickup ? !!pickup.publishToken : cfg.service === 'dot' && !!cfg.publishToken) && data.publish === true }
  } catch {}
  return { maxLength: 1600, publish: false }
}

export function clientHint(token: string) {
  try {
    return decodeJwt(token).client_id
  } catch {
    return undefined
  }
}

async function issuerKeys(issuer: string) {
  const signal = AbortSignal.timeout(timeout)
  async function get(url: string) {
    const u = httpsUrl(url)
    const options = { hostname: u.hostname, port: u.port || 443, path: u.pathname + u.search }
    const r = await request(true, options, undefined, signal, true)
    demand(r.status === 200)
    return JSON.parse(r.body)
  }
  const discovery = await get(issuer.replace(/\/$/, '') + '/.well-known/openid-configuration')
  demand(discovery.issuer === issuer && typeof discovery.jwks_uri === 'string')
  const jwks = await get(discovery.jwks_uri)
  demand(jwks.keys?.length)
  return createLocalJWKSet(jwks)
}

function connectorVerifier({ issuer, resource, work, pulls }: Config) {
  const subjects = new Map<string, string>()
  if (work) subjects.set(work.client, work.subject)
  for (const p of pulls) if (p.mcpClient) subjects.set(p.mcpClient, p.mcpSubject)
  let cache: { until: number; keys: ReturnType<typeof issuerKeys> } | undefined
  const verify = async (token: string, client: string, subject: string) => {
    if (!cache || cache.until <= Date.now()) {
      cache = { until: Date.now() + 30_000, keys: issuerKeys(issuer) }
    }
    const keys = await cache.keys
    try {
      const { payload, protectedHeader } = await jwtVerify(token, keys, {
        algorithms: ['RS256'],
        issuer,
        audience: resource,
        subject,
        requiredClaims: ['exp', 'iat'],
      })
      const issued = payload.iat ?? NaN
      const active =
        protectedHeader.typ === 'at+jwt' &&
        payload.client_id === client &&
        Number.isFinite(issued) && issued <= Date.now() / 1000
      return { ...payload, active }
    } catch (e) {
      if (!(e instanceof errors.JOSEError) || e instanceof errors.JWKSInvalid) throw e
      return { active: false }
    }
  }
  return { subjects, verify }
}

export function liveHooks(cfg: Config): Hooks {
  const { subjects, verify } = connectorVerifier(cfg)
  const entry = async (id: string) => new (await import('@napi-rs/keyring')).AsyncEntry('agentdesk-mailbox', id)
  return {
    now: Date.now,
    callback: (url, body, headers, ms, readBody) => callbackPost(callbackUrl(url, cfg.origin), body, headers, ms, readBody),
    secrets: {
      get: async (id) => (await entry(id)).getPassword(AbortSignal.timeout(timeout)),
      set: async (id, value) => (await entry(id)).setPassword(value, AbortSignal.timeout(timeout)),
      remove: async (id) => (await entry(id)).deleteCredential(AbortSignal.timeout(timeout)),
    },
    introspect: async (token) => {
      const client = clientHint(token)
      if (typeof client === 'string') {
        const subject = subjects.get(client)
        if (subject !== undefined) return verify(token, client, subject)
      }
      const u = httpsUrl(cfg.introspection)
      const form = new URLSearchParams({ token, token_type_hint: 'access_token' })
      const formValue = (s: string) => new URLSearchParams({ v: s }).toString().slice(2)
      const auth = Buffer.from(formValue(cfg.client) + ':' + formValue(cfg.clientSecret)).toString('base64')
      const r = await request(
        true,
        {
          hostname: u.hostname,
          port: u.port || 443,
          path: u.pathname,
          headers: {
            'content-type': 'application/x-www-form-urlencoded',
            authorization: 'Basic ' + auth,
          },
        },
        form.toString(),
        AbortSignal.timeout(timeout),
        true,
      )
      demand(r.status === 200)
      return JSON.parse(r.body)
    },
  }
}

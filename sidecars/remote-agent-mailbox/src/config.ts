import { isIP } from 'node:net'
import { isAbsolute } from 'node:path'

export function demand(ok: unknown): asserts ok {
  if (!ok) throw new Error('invalid mailbox configuration or input')
}

function socket(raw: string) {
  const u = new URL('http://' + raw)
  const address = u.hostname.replace(/^\[|\]$/g, '')
  const port = Number(u.port || 80)
  demand(
    u.host === raw &&
      !u.username &&
      !u.password &&
      u.pathname === '/' &&
      !u.search &&
      !u.hash &&
      ((isIP(address) === 4 && address.startsWith('127.')) || address === '::1') &&
      port > 0,
  )
  return { host: raw, address, port }
}

export function httpsUrl(value: string) {
  const u = new URL(value)
  demand(u.protocol === 'https:' && !u.username && !u.password && !u.hash)
  return u
}

function extras(env: NodeJS.ProcessEnv) {
  const group = (...names: string[]) => {
    const values = names.map((name) => env['ADK_MAILBOX_' + name])
    if (values.every((v) => v === undefined)) return
    return values.map((v) => {
      demand(v && v.trim() === v)
      return v
    })
  }
  const routine = group('GROK_URL', 'GROK_KEY', 'GROK_OWNER', 'GROK_CLIENT_ID')
  const oheasy = group('PICKLE_BIN', 'PICKLE_HOME')
  if (routine) demand(!isIP(httpsUrl(routine[0]).hostname.replace(/^\[|\]$/g, '')) && /^[\x21-\x7e]+$/.test(routine[1]))
  if (oheasy) demand(oheasy.every(isAbsolute))
  return {
    grok: routine && { url: routine[0], key: routine[1], owner: routine[2], client: routine[3] },
    pickle: oheasy && { bin: oheasy[0], home: oheasy[1], userHome: env.HOME, path: env.PATH },
  }
}

export function config(env: NodeJS.ProcessEnv) {
  const get = (k: string) => {
    const v = env['ADK_MAILBOX_' + k]
    demand(v && v.trim() === v)
    return v
  }
  const register = socket(env.ADK_MAILBOX_REGISTER || '127.0.0.1:43101')
  const replies = socket(env.ADK_MAILBOX_REPLIES || '127.0.0.1:43102')
  const mcp = socket(env.ADK_MAILBOX_MCP || '127.0.0.1:43103')
  demand(new Set([register.host, replies.host, mcp.host]).size === 3)
  const resource = get('RESOURCE'),
    issuer = get('ISSUER'),
    introspection = get('INTROSPECTION'),
    origin = get('CALLBACK_ORIGIN')
  const u = httpsUrl(resource)
  demand(u.pathname === '/mcp' && !u.search && !httpsUrl(issuer).search && !httpsUrl(introspection).search)
  demand(httpsUrl(origin).origin === origin && !isIP(new URL(origin).hostname.replace(/^\[|\]$/g, '')))
  const raw = get('KEY'),
    key = Buffer.from(raw, 'base64'),
    state = get('STATE')
  demand(key.length === 32 && key.toString('base64') === raw && isAbsolute(state))
  const service = env.ADK_MAILBOX_SERVICE ?? 'dot'
  demand(
    /^[a-z][a-z0-9_-]{0,63}$/.test(service) &&
      !['grok', 'grokbot', 'pickle', 'muse'].includes(service.replace(/[-_]/g, '')),
  )
  return {
    register,
    replies,
    mcp,
    resource,
    issuer,
    introspection,
    origin,
    state,
    key,
    owner: get('OWNER'),
    service,
    client: get('CLIENT'),
    clientSecret: get('CLIENT_SECRET'),
    ...extras(env),
  }
}

export type Config = ReturnType<typeof config>
export const scopes = ['mailbox:read', 'mailbox:write', 'mailbox:events']
export const limit = 600_000
export const timeout = 4_000

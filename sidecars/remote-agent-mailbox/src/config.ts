import { isIP } from 'node:net'
import { isAbsolute, join } from 'node:path'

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
  demand(service !== 'gemini' && /^[a-z][a-z0-9_-]{0,63}$/.test(service) && !/^(grok(bot)?|pickleb?|muse)$/.test(service.replace(/[-_]/g, '')))
  const dotClient = env.ADK_MAILBOX_DOT_CLIENT === undefined ? undefined : get('DOT_CLIENT')
  const work = env.ADK_MAILBOX_WORK_SUBJECT
    ? { subject: get('WORK_SUBJECT'), client: get('WORK_CLIENT'), token: get('WORK_TOKEN') }
    : undefined
  if (work) demand(work.client !== dotClient && work.subject !== get('OWNER') && /^[!-~]{32,}$/.test(work.token) && work.token !== env.ADK_MAILBOX_PUBLISH_TOKEN)
  const owner = get('OWNER'), client = get('CLIENT')
  const clients = new Set([client, dotClient, work?.client])
  const accounts = new Set(['pickle', 'pickle-b', 'muse', 'gemini'])
  for (const variable of Object.keys(env)) {
    const binding = /^(ADK_MAILBOX_.+)_MCP_(CLIENT|SUBJECT)$/.exec(variable)
    if (binding && env[variable] !== undefined) demand(env[binding[1] + '_PULL'] !== undefined)
    if (!variable.startsWith('ADK_MAILBOX_') || !variable.endsWith('_PULL')) continue
    const raw = variable.slice('ADK_MAILBOX_'.length, -'_PULL'.length)
    demand(/^[A-Z][A-Z0-9_]{0,63}$/.test(raw))
    const name = raw.toLowerCase().replaceAll('_', '-')
    demand(name !== service.replaceAll('_', '-') &&
      (accounts.has(name) || !/^(dot|grok(bot)?|pickleb?|muse)$/.test(name.replaceAll('-', ''))))
    accounts.add(name)
  }
  const pulls = [...accounts].map(name => {
    const variable = 'ADK_MAILBOX_' + name.toUpperCase().replaceAll('-', '_')
    const enabled = env[variable + '_PULL'] === '1'
    const mcpClient = env[variable + '_MCP_CLIENT']
    const mcpSubject = env[variable + '_MCP_SUBJECT'] ?? owner
    if (mcpClient !== undefined) {
      demand(name !== 'gemini' && /^\S+$/.test(mcpClient) && !clients.has(mcpClient))
      demand(mcpSubject && mcpSubject.trim() === mcpSubject)
      clients.add(mcpClient)
    } else demand(env[variable + '_MCP_SUBJECT'] === undefined)
    const mcp = name === 'gemini' || mcpClient !== undefined
    if (name === 'gemini' && enabled) demand(work)
    const publishToken = env[variable + '_PUBLISH_TOKEN']
    if (publishToken !== undefined) demand(/^[!-~]{32,}$/.test(publishToken))
    return { service: name, enabled, mcp, mcpClient, mcpSubject, path: join(state, name + '.sha256'), publishToken }
  })
  const tokens = [work?.token, env.ADK_MAILBOX_PUBLISH_TOKEN, ...pulls.map(p => p.publishToken)].filter(Boolean)
  demand(new Set(tokens).size === tokens.length)
  return {
    pulls,
    work,
    dotClient,
    register,
    replies,
    mcp,
    resource,
    issuer,
    introspection,
    origin,
    state,
    key,
    publishToken: service === 'dot' && /^[!-~]{32,}$/.test(env.ADK_MAILBOX_PUBLISH_TOKEN ?? '') ? env.ADK_MAILBOX_PUBLISH_TOKEN : undefined,
    owner,
    service,
    client,
    clientSecret: get('CLIENT_SECRET'),
  }
}

export type Config = ReturnType<typeof config>
export type Pickup = Config['pulls'][number]
export const scopes = ['mailbox:read', 'mailbox:write', 'mailbox:events']
export const limit = 600_000
export const timeout = 4_000

export const workScopes = ['work:submit', 'work:read']
export const pickupScopes = ['pickup:read', 'pickup:reply']

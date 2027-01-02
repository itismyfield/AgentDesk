import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import { once } from 'node:events'
import { mkdtemp, readFile, writeFile, unlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { DatabaseSync } from 'node:sqlite'
import { join } from 'node:path'
import { execFileSync, spawn } from 'node:child_process'
import https from 'node:https'
import dns from 'node:dns/promises'
import { publicAddress, callbackUrl, callbackPost, liveHooks } from '../dist/transport.js'
import { createHash, generateKeyPairSync, randomBytes, randomUUID, sign } from 'node:crypto'
import { Webhook } from 'standardwebhooks'
import { SignJWT } from 'jose'
import { config } from '../dist/config.js'
import { launch } from '../dist/server.js'

const at = (server) => '127.0.0.1:' + server.address().port
async function listen(handler) {
  const server = http.createServer((q, r) => {
    if (q.method !== 'POST' || !handler) return r.writeHead(405, { connection: 'close' }).end()
    return handler(q, r)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return server
}
const stop = (server) => new Promise((resolve) => server.close(resolve))
async function mailboxAddresses() {
  const register = await listen()
  let mcp
  try {
    mcp = await listen()
    return { ADK_MAILBOX_REGISTER: at(register), ADK_MAILBOX_MCP: at(mcp) }
  } finally {
    await stop(register)
    if (mcp) await stop(mcp)
  }
}
async function fixture(t, { work = false, version = '2025-11-25', verificationMs = 0, modern = false } = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'adk-sidecar-'))
  let now = Date.now(),
    wire = [],
    events = [],
    committed = new Map(),
    mode = 204
  const firstCommit = Promise.withResolvers()
  const delivered = []
  const probe = { state: 'waiting' }
  const replies = await listen(async (req, res) => {
    const chunks = []
    for await (const c of req) chunks.push(c)
    const { service } = JSON.parse(Buffer.concat(chunks))
    const publishToken = service ? env['ADK_MAILBOX_' + service.toUpperCase().replaceAll('-', '_') + '_PUBLISH_TOKEN'] : cfg.publishToken
    const authenticated = !!publishToken && req.headers.authorization === 'Bearer ' + publishToken
    if (req.url === '/work') {
      assert.ok(work && req.headers.authorization === 'Bearer ' + env.ADK_MAILBOX_WORK_TOKEN)
      const { principal, action } = JSON.parse(Buffer.concat(chunks))
      assert.match(principal, /^[a-f0-9]{64}$/)
      if (!inbound.has(principal)) return res.writeHead(404).end()
      if (action.tool === 'probe') return res.writeHead(200).end(JSON.stringify(probe))
      wire.push(action)
      if (mode >= 400) return res.writeHead(mode).end('private')
      const result = action.tool === 'work_result' ? { state: 'final', answer: 'done' } : { state: 'waiting' }
      return res.writeHead(200).end(JSON.stringify({ ...result, debug: 'private' }))
    }
    if (req.url === '/capabilities') {
      if (!modern) return res.writeHead(404).end()
      return res.writeHead(200).end(JSON.stringify({ max_utf16: 8000, publish: authenticated }))
    }
    if (req.url === '/publish') assert.ok(modern && authenticated)
    else {
      assert.equal(req.url, '/replies')
      assert.equal(req.headers.authorization, undefined)
    }
    const m = JSON.parse(Buffer.concat(chunks))
    wire.push(m)
    if (mode === 204 || mode === 0) {
      delivered.push(m)
      if (['final', 'pickle_final'].includes(m.kind) && !committed.has(m.request_id)) {
        committed.set(m.request_id, m.text)
        firstCommit.resolve(m)
      }
    }
    if (mode === 0) res.destroy()
    else {
      res.writeHead(mode)
      res.end()
    }
  })
  const token = randomBytes(24).toString('hex'),
    secret = 'wh' + 'sec_' + randomBytes(32).toString('base64')
  const env = {
    ...await mailboxAddresses(),
    ADK_MAILBOX_REPLIES: at(replies),
    ADK_MAILBOX_STATE: dir,
    ADK_MAILBOX_PUBLISH_TOKEN: modern ? randomBytes(32).toString('hex') : undefined,
    ADK_MAILBOX_KEY: randomBytes(32).toString('base64'),
    ADK_MAILBOX_RESOURCE: 'https://mailbox.example.invalid/mcp',
    ADK_MAILBOX_ISSUER: 'https://idp.example.invalid',
    ADK_MAILBOX_INTROSPECTION: 'https://idp.example.invalid/introspect',
    ADK_MAILBOX_CLIENT: 'test-client',
    ADK_MAILBOX_CLIENT_SECRET: randomUUID(),
    ADK_MAILBOX_OWNER: 'test-subject',
    ADK_MAILBOX_CALLBACK_ORIGIN: 'https://events.example.invalid',
  }
  if (work) Object.assign(env, {
    ADK_MAILBOX_WORK_TOKEN: randomBytes(32).toString('hex'),
    ADK_MAILBOX_WORK_SUBJECT: 'connector',
    ADK_MAILBOX_WORK_CLIENT: 'web',
  })
  const cfg = config(env)
  const inbound = new Set()
  if (work) inbound.add(createHash('sha256').update(JSON.stringify([cfg.issuer, cfg.resource, 'connector', 'web'])).digest('hex'))
  const secrets = new Map()
  const claims = {
    active: true,
    iss: cfg.issuer,
    sub: cfg.owner,
    aud: cfg.resource,
    exp: Math.floor(now / 1000) + 3600,
    scope: 'mailbox:read mailbox:write mailbox:events',
  }
  let wakeStatus = 204,
    currentSecret = secret,
    challenges = 0,
    goodEcho = true
  const hooks = {
    now: () => now,
    introspect: async (tok) => (tok === token ? claims : { active: false }),
    secrets: {
      get: async (id) => secrets.get(id),
      set: async (id, v) => secrets.set(id, v),
      remove: async (id) => secrets.delete(id),
    },
    callback: async (url, body, headers) => {
      assert.equal(url, 'https://events.example.invalid/callback')
      const data = new Webhook(currentSecret).verify(body, headers)
      if (data.type === 'verification') {
        challenges++
        now += verificationMs
        return { status: 200, body: JSON.stringify({ challenge: goodEcho ? data.challenge : 'invalid' }) }
      }
      events.push({ data, headers })
      if (wakeStatus === 0) throw new Error('timeout')
      return { status: wakeStatus, body: '' }
    },
  }
  let app = await launch(cfg, hooks)
  t.after(async () => {
    await app.close()
    await stop(replies)
  })
  const post = (address, path, body, headers = {}) =>
    fetch('http://' + address + path, {
      method: 'POST',
      headers: { 'content-type': 'application/json', connection: 'close', ...headers },
      body: JSON.stringify(body),
    })
  const rpc = (method, params = {}, bearer = token, headerVersion = version) =>
    post(
      cfg.mcp.host,
      '/mcp',
      { jsonrpc: '2.0', id: 1, method, params },
      {
        accept: 'application/json, text/event-stream',
        ...(headerVersion ? { 'mcp-protocol-version': headerVersion } : {}),
        ...(bearer ? { authorization: 'Bearer ' + bearer } : {}),
      },
    )
  const call = async (name, args, bearer) =>
    (await (await rpc('tools/call', { name, arguments: args }, bearer)).json()).result
  const subscribe = async (key = currentSecret, lease = {}) =>
    await (
      await rpc('events/subscribe', {
        name: 'mailbox.requested',
        arguments: {},
        delivery: { mode: 'webhook', url: 'https://events.example.invalid/callback', secret: key },
        cursor: null,
        ...lease,
      })
    ).json()
  const register = (id, text = 'question', service = 'dot') =>
    post(cfg.register.host, '/requests', { request_id: id, service, text })
  return {
    hooks,
    probe,
    inbound,
    cfg,
    env,
    dir,
    claims,
    wire,
    events,
    committed,
    delivered,
    firstCommit: firstCommit.promise,
    token,
    secret,
    secrets,
    now: hooks.now,
    challenges: () => challenges,
    rotate: () => {
      currentSecret = 'wh' + 'sec_' + randomBytes(32).toString('base64')
    },
    badEcho: () => {
      goodEcho = false
    },
    subscribe,
    register,
    call,
    rpc,
    post,
    flush: () => app.flush(),
    restart: async (overrides = {}, nextHooks = hooks) => {
      await app.close()
      app = await launch({ ...cfg, ...overrides }, nextHooks)
    },
    advance: (ms) => {
      now += ms
    },
    setModern: (value) => { modern = value },
    setReply: (status) => {
      mode = status
    },
    setWake: (status) => {
      wakeStatus = status
    },
  }
}

test('the existing grant reads, commits concurrent identical finals once and publishes without a request', async (t) => {
  const f = await fixture(t, { modern: true }), id = randomUUID()
  assert.equal((await f.rpc('tools/list', {}, '')).status, 401)
  const initialized = await (
    await f.rpc('initialize', {
      protocolVersion: '2025-11-25',
      capabilities: {},
      clientInfo: { name: 'fake', version: '1' },
    })
  ).json()
  assert.deepEqual(initialized.result.capabilities.events, {})
  assert.ok((await f.subscribe()).result.id)
  assert.equal((await f.register(id)).status, 202)
  await f.flush()
  assert.deepEqual(
    f.events.map((x) => x.data.data),
    [{ request_id: id }],
  )
  assert.equal((await f.register(id)).status, 202)
  assert.equal((await f.register(id, 'different')).status, 409)
  assert.match((await f.call('read_request', { request_id: id })).content[0].text, /question/)
  const answers = await Promise.all([1, 2].map(() => f.call('reply', { request_id: id, text: 'done' })))
  assert.ok(answers.every((a) => !a.isError))
  const post = { publication_id: randomUUID(), text: 'notice' }
  assert.match((await f.call('publish_message', post)).content[0].text, /accepted/)
  assert.deepEqual(f.wire, [{ request_id: id, kind: 'final', text: 'done' }, post])
  const { tools } = (await (await f.rpc('tools/list')).json()).result
  assert.deepEqual(tools.map((x) => x.name).sort(), ['publish_message', 'read_request', 'reply', 'report_progress'])
  const conflict = await f.call('reply', { request_id: id, text: 'other' })
  assert.equal(conflict.isError, true)
  assert.match(conflict.content[0].text, /409/)
  assert.equal(f.events.length, 1)
})

test('2025-03-26 performs a complete mailbox exchange without a version header', async (t) => {
  const f = await fixture(t, { version: null }),
    id = randomUUID()
  const init = await (
    await f.rpc('initialize', {
      protocolVersion: '2025-03-26',
      capabilities: {},
      clientInfo: { name: 'legacy', version: '1' },
    })
  ).json()
  assert.equal(init.result.protocolVersion, '2025-03-26')
  assert.equal((await f.rpc('tools/list', {}, f.token, '1999-01-01')).status, 400)
  const list = await f.rpc('tools/list')
  assert.equal(list.status, 200)
  assert.ok((await list.json()).result.tools.some((tool) => tool.name === 'reply'))
  assert.ok((await f.subscribe()).result.id)
  assert.equal((await f.register(id)).status, 202)
  assert.match((await f.call('read_request', { request_id: id })).content[0].text, /question/)
  assert.equal((await f.call('reply', { request_id: id, text: 'done' })).content[0].text, 'accepted (204)')
  assert.deepEqual(f.wire, [{ request_id: id, kind: 'final', text: 'done' }])
})

test('requested subscription lifetime starts after verification and respects the grant and server caps', async (t) => {
  const f = await fixture(t, { verificationMs: 500 })
  const subscribe = (params) => f.subscribe(undefined, params)
  let r = await subscribe({ ttlMs: 100, maxAgeMs: 60_000 })
  assert.ok(r.result, 'a short lease must survive the callback challenge')
  assert.equal(Date.parse(r.result.refreshBefore), f.now() + 100)
  const oldRequest = randomUUID()
  f.setWake(502)
  assert.equal((await f.register(oldRequest)).status, 202)
  await f.flush()
  f.rotate()
  r = await subscribe({ ttlMs: 300_000, maxAgeMs: 0 })
  assert.equal(Date.parse(r.result.refreshBefore), f.now() + 300_000)
  assert.equal(r.result.cursor, null)
  f.advance(1000)
  f.setWake(204)
  await f.flush()
  assert.deepEqual(f.events.map((e) => e.data.data), [{ request_id: oldRequest }])
  r = await subscribe({ ttlMs: null })
  assert.equal(Date.parse(r.result.refreshBefore), f.claims.exp * 1000)
  f.claims.exp += 2 * 86400
  r = await subscribe({ ttlMs: 2 * 86_400_000, maxAgeMs: null })
  assert.equal(Date.parse(r.result.refreshBefore), f.now() + 86_400_000)
  for (const params of [{ ttlMs: 0 }, { ttlMs: -1 }, { ttlMs: '100' }, { maxAgeMs: -1 }])
    assert.ok((await subscribe(params)).error)
})

test('disabled services and absent or unverified subscription refuse registration before committing', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  assert.equal((await f.register(id)).status, 403)
  f.badEcho()
  assert.equal((await f.subscribe()).error.code, -32015)
  for (const service of ['dot', 'muse'])
    assert.equal((await f.register(id, 'input', service)).status, 403)
  assert.equal(f.events.length, 0)
  assert.equal(f.secrets.size, 0)
})

test('same identity renews and rotates; unsubscribe fences old wakes even after resubscription', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  const initial = (await f.subscribe()).result
  assert.equal((await f.subscribe()).result.id, initial.id)
  assert.equal(f.challenges(), 1)
  f.rotate()
  assert.equal((await f.subscribe()).result.id, initial.id)
  assert.equal(f.challenges(), 2)
  f.setWake(502)
  assert.equal((await f.register(id)).status, 202)
  await f.flush()
  const match = {
    name: 'mailbox.requested',
    arguments: {},
    delivery: { mode: 'webhook', url: 'https://events.example.invalid/callback' },
  }
  for (let i = 0; i < 2; i++)
    assert.deepEqual((await (await f.rpc('events/unsubscribe', match)).json()).result, {})
  assert.equal(f.secrets.size, 0)
  assert.equal((await f.register(randomUUID())).status, 403)
  assert.equal((await f.subscribe()).result.id, initial.id)
  f.advance(2000)
  await f.flush()
  assert.equal(f.events.length, 1)
})

test('only the fixed owner with current resource, issuer, grant and tool scope can read and write', async (t) => {
  const f = await fixture(t, { modern: true }), id = randomUUID()
  await f.subscribe()
  await f.register(id)
  const original = { ...f.claims }
  for (const mutate of [
    { aud: 'other' },
    { iss: 'other' },
    { exp: 0 },
    { active: false },
    { nbf: original.exp + 10000 },
    { token_type: 'refresh' },
  ]) {
    Object.assign(f.claims, original, mutate)
    assert.equal((await f.rpc('tools/call', { name: 'read_request', arguments: { request_id: id } })).status, 401)
    f.advance(5001)
    for (const k in mutate) if (!(k in original)) delete f.claims[k]
  }
  Object.assign(f.claims, original, { sub: 'another-owner' })
  assert.equal((await f.rpc('tools/list')).status, 403)
  f.advance(5001)
  Object.assign(f.claims, original, { scope: 'mailbox:read' })
  assert.equal((await f.call('reply', { request_id: id, text: 'no' })).isError, true)
  assert.equal((await f.call('publish_message', { publication_id: randomUUID(), text: 'no' })).isError, true)
  assert.deepEqual((await (await f.rpc('tools/list')).json()).result.tools.map((x) => x.name), ['read_request'])
  assert.equal((await f.call('read_request', { request_id: id, service: 'other' })).isError, true)
  assert.equal(f.wire.length, 0)
})

function signedAccess(issuer, typ = 'at+jwt', client_id) {
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString('base64url')
  const { privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' })
  const input = encode({ alg: 'ES256', typ }) + '.' + encode({ iss: issuer, client_id })
  const signature = sign('sha256', Buffer.from(input), { key: privateKey, dsaEncoding: 'ieee-p1363' })
  return input + '.' + signature.toString('base64url')
}

async function introspectedStatus(f, bearer, changes = {}) {
  f.advance(5001)
  const { iss, ...metadata } = f.claims
  f.hooks.introspect = async (token) => (token === bearer ? { ...metadata, ...changes } : { active: false })
  return (await f.rpc('tools/list', {}, bearer)).status
}

test('issuer fallback accepts an introspected access token without granting token-supplied privileges', async (t) => {
  const f = await fixture(t)
  const bearer = signedAccess(f.cfg.issuer)
  assert.equal(await introspectedStatus(f, bearer), 200)
  assert.equal(await introspectedStatus(f, bearer, { active: false }), 401)
  assert.equal(await introspectedStatus(f, bearer, { aud: f.cfg.issuer }), 401)
  assert.equal(await introspectedStatus(f, bearer, { exp: 0 }), 401)
  assert.equal(await introspectedStatus(f, bearer, { sub: 'other-subject' }), 403)
  assert.equal(await introspectedStatus(f, bearer, { scope: '' }), 403)
})

test('issuer fallback refuses active refresh and malformed tokens', async (t) => {
  const f = await fixture(t)
  assert.equal(await introspectedStatus(f, f.token), 401)
  assert.equal(await introspectedStatus(f, signedAccess(undefined)), 401)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.issuer, 'rt+jwt')), 401)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.issuer), { token_type: 'refresh' }), 401)
})

test('issuer fallback refuses different and conflicting issuers', async (t) => {
  const f = await fixture(t)
  const bearer = signedAccess(f.cfg.issuer)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.resource)), 401)
  assert.equal(await introspectedStatus(f, bearer, { iss: f.cfg.resource }), 401)
  assert.equal(await introspectedStatus(f, bearer, { iss: null }), 401)
})

test('private endpoints, prospectively public metadata, methods, hosts, origins and callback restrictions', async (t) => {
  const f = await fixture(t)
  const base = 'http://' + f.cfg.mcp.host
  const meta = await (await fetch(base + '/.well-known/oauth-protected-resource/mcp')).json()
  assert.deepEqual(meta.authorization_servers, [f.cfg.issuer])
  assert.deepEqual(meta.scopes_supported.sort(), ['mailbox:events', 'mailbox:read', 'mailbox:write'])
  assert.equal((await fetch(base + '/mcp')).status, 405)
  assert.equal((await f.post(f.cfg.mcp.host, '/requests', {})).status, 404)
  assert.equal((await f.post(f.cfg.mcp.host, '/replies', {})).status, 404)
  assert.equal((await f.post(f.cfg.register.host, '/mcp', {})).status, 404)
  assert.equal((await f.post(f.cfg.register.host, '/requests', {}, { origin: f.cfg.resource })).status, 403)
  assert.equal(
    (await f.post(f.cfg.register.host, '/requests', {}, { 'x-forwarded-for': '127.0.0.1' })).status,
    403,
  )
  assert.equal((await f.post(f.cfg.mcp.host, '/mcp', {}, { origin: 'https://other.invalid' })).status, 403)
  const wrongHost = await new Promise((resolve) =>
    http
      .request(
        {
          hostname: '127.0.0.1',
          port: f.cfg.mcp.port,
          path: '/.well-known/oauth-protected-resource/mcp',
          headers: { host: 'other.invalid' },
        },
        (r) => {
          r.resume()
          resolve(r.statusCode)
        },
      )
      .end(),
  )
  assert.equal(wrongHost, 403)
  const lines = []
  const output = t.mock.method(process.stderr, 'write', (line) => {
    lines.push(line)
    return true
  })
  try {
    const denied = await f.subscribe(f.secret, { delivery: { mode: 'webhook', url: f.cfg.resource, secret: f.secret } })
    assert.ok(denied.error)
    assert.deepEqual(lines, ['mailbox callback origin refused: ' + new URL(f.cfg.resource).origin + '\n'])
    assert.equal(f.challenges(), 0)
  } finally {
    output.mock.restore()
  }
  assert.equal(
    (
      await f.post(f.cfg.register.host, '/requests', {
        request_id: randomUUID(),
        text: 'x',
        service: 'dot',
        channel: 'no',
      })
    ).status,
    400,
  )
  for (const ip of [
    '127.0.0.1',
    '::1',
    '::ffff:127.0.0.1',
    '10.0.0.1',
    '169.254.1.1',
    '100.64.0.1',
    '2001:db8::1',
    'fe80::1',
    '64:ff9b::1',
  ])
    assert.equal(publicAddress(ip), false)
  for (const raw of [
    'http://events.example.invalid/callback',
    'https://127.0.0.1/callback',
    'https://idp.example.invalid/cb',
    'https://user@events.example.invalid/cb',
  ])
    assert.throws(() => callbackUrl(raw, f.cfg.origin))
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_REGISTER: '0.0.0.0:12345' }))
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_REPLIES: f.cfg.register.host }))
})

test('publication needs write and a negotiated credential, never selects a destination or wakes a request', async (t) => {
  const f = await fixture(t, { modern: true })
  f.claims.scope = 'mailbox:write'
  const tool = async () => (await (await f.rpc('tools/list')).json()).result.tools.find((x) => x.name === 'publish_message')
  const args = { publication_id: randomUUID(), text: '작업 완료 🧪'.repeat(400) }
  const send = (changes = {}) => f.call('publish_message', { ...args, ...changes })
  await f.restart({ publishToken: undefined })
  assert.equal(await tool(), undefined)
  assert.equal((await send()).content[0].text, 'not authorized')
  await f.restart()
  assert.equal((await tool()).inputSchema.additionalProperties, false)
  for (const extra of [{ channel: 'elsewhere' }, { text: ' ' }, { text: '😀'.repeat(4001) }, { publication_id: 'bad' }])
    assert.ok((await send(extra)).isError)
  f.setReply(503)
  assert.match((await send()).content[0].text, /pending/)
  const db = await readFile(join(f.dir, 'mailbox.sqlite'))
  assert.ok(!db.includes(args.text) && !db.includes(f.cfg.publishToken))
  f.setModern(false)
  await f.restart()
  f.advance(2000)
  await f.flush()
  assert.equal(await tool(), undefined)
  assert.deepEqual(f.wire, [args])
  f.setModern(true)
  f.setReply(204)
  f.advance(5000)
  await f.flush()
  assert.match((await send()).content[0].text, /accepted/)
  assert.match((await send({ text: 'changed' })).content[0].text, /409/)
  assert.deepEqual(f.delivered, [args])
  assert.deepEqual(f.events, [])
})

test('only an immediate publication refusal releases the ID, a pending publication survives 429 and restart', async (t) => {
  const f = await fixture(t, { modern: true })
  const pending = { publication_id: randomUUID(), text: 'retain this notice' }
  const send = (args) => f.call('publish_message', args)
  f.setReply(429)
  assert.match((await send(pending)).content[0].text, /429/)
  f.setReply(503)
  assert.match((await send(pending)).content[0].text, /pending/)
  f.setReply(429)
  f.advance(2000)
  await f.flush()
  await f.restart()
  f.setReply(204)
  f.advance(3_599_000)
  await f.flush()
  assert.deepEqual(f.delivered, [])
  f.advance(1000)
  await f.flush()
  assert.deepEqual(f.delivered, [pending])
})

test('a long progress report and final survive a legacy peer and resume in order', async (t) => {
  const f = await fixture(t, { modern: true }), request_id = randomUUID()
  const progress = '한'.repeat(4000), text = '😀'.repeat(4000)
  const limit = async () => (await (await f.rpc('tools/list')).json()).result.tools
    .find((x) => x.name === 'reply').inputSchema.properties.text.maxLength
  await f.subscribe()
  await f.register(request_id)
  await f.flush()
  assert.equal(await limit(), 8000)
  f.setReply(503)
  await f.call('report_progress', { request_id, text: 'first' })
  await f.call('report_progress', { request_id, text: progress })
  assert.ok((await f.call('reply', { request_id, text: text + 'x' })).isError)
  assert.match((await f.call('reply', { request_id, text })).content[0].text, /pending/)
  f.setModern(false)
  f.setReply(204)
  await f.restart()
  f.advance(2000)
  await f.flush()
  await f.flush()
  assert.equal(await limit(), 1600)
  assert.deepEqual(f.delivered.map((x) => x.text), ['first'])
  assert.ok(f.wire.every((x) => x.text === 'first'))
  f.setModern(true)
  f.advance(5000)
  await f.flush()
  await f.flush()
  assert.deepEqual(f.delivered.map((x) => x.text), ['first', progress, text])
})

test('nonblank 1600 UTF-16 limit; identical progress suppressed and nothing follows final', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  await f.subscribe()
  await f.register(id)
  for (const text of [' ', '🙂'.repeat(801), String.fromCharCode(0xd800)])
    assert.equal((await f.call('report_progress', { request_id: id, text })).isError, true)
  for (const text of ['🙂'.repeat(800), 'different', '🙂'.repeat(800)])
    assert.equal((await f.call('report_progress', { request_id: id, text })).isError, false)
  assert.equal((await f.call('reply', { request_id: id, text: 'bad\0answer' })).isError, true)
  await f.call('reply', { request_id: id, text: 'final' })
  assert.equal((await f.call('report_progress', { request_id: id, text: 'too late' })).isError, true)
  assert.deepEqual(
    f.wire.map((x) => x.kind),
    ['progress', 'progress', 'final'],
  )
})

for (const status of [401, 429, 0, 408, 502])
  test('wake ' + status + ' posts progress once and never manufactures a final', async (t) => {
    const f = await fixture(t),
      id = randomUUID()
    await f.subscribe()
    f.setWake(status)
    await f.register(id)
    for (let i = 0; i < 5; i++) {
      await f.flush()
      f.advance(5000)
    }
    assert.equal(f.events.length, [0, 408, 502].includes(status) ? 3 : 1)
    assert.equal(new Set(f.events.map((e) => e.data.eventId)).size, 1)
    assert.ok(f.events.every((e) => e.data.eventId === e.headers['webhook-id']))
    assert.equal(new Set(f.events.map((e) => JSON.stringify(e.data))).size, 1)
    assert.deepEqual(
      f.wire.map((x) => [x.kind, x.request_id]),
      [['progress', id]],
    )
    f.setWake(204)
    assert.equal((await f.call('reply', { request_id: id, text: 'actual answer' })).isError, false)
  })

test('lost committed final replays identical bytes across restart; body and challenge do not enter DB in plaintext', async (t) => {
  const f = await fixture(t),
    id = randomUUID(),
    q = 'private-text-' + randomUUID(),
    a = 'private-answer-' + randomUUID()
  await f.subscribe()
  await f.register(id, q)
  await f.flush()
  const db = () => readFile(join(f.dir, 'mailbox.sqlite'))
  for (const text of [q, f.token, f.secret, 'https://events.example.invalid/callback'])
    assert.equal((await db()).includes(text), false)
  f.setReply(0)
  const first = await f.call('reply', { request_id: id, text: a })
  assert.match(first.content[0].text, /pending/)
  assert.equal((await db()).includes(a), false)
  await f.restart()
  f.setReply(204)
  f.advance(2000)
  await f.flush()
  assert.equal((await f.call('reply', { request_id: id, text: a })).isError, false)
  assert.equal((await f.call('reply', { request_id: id, text: 'conflict' })).isError, true)
  assert.equal(f.wire.length, 2)
  assert.deepEqual(f.wire[0], f.wire[1])
  assert.equal(f.committed.size, 1)
  assert.equal(f.committed.get(id), a)
  assert.equal(f.events.length, 1)
})

test('reply retry classification and deadline never recreate a closed request', async (t) => {
  const f = await fixture(t)
  await f.subscribe()
  for (const code of [400, 403, 404, 409, 410]) {
    const id = randomUUID()
    await f.register(id)
    f.setReply(code)
    const a = await f.call('reply', { request_id: id, text: 'value' })
    assert.match(a.content[0].text, new RegExp(String(code)))
    assert.equal(a.isError, true)
    await f.flush()
    assert.equal(f.wire.filter((m) => m.request_id === id).length, 1)
  }
  const id = randomUUID()
  await f.register(id)
  f.setReply(503)
  assert.match((await f.call('reply', { request_id: id, text: 'delayed' })).content[0].text, /pending/)
  f.advance(601000)
  f.setReply(204)
  await f.flush()
  assert.equal((await f.call('reply', { request_id: id, text: 'delayed' })).content[0].text, 'outcome unknown')
  t.after(() => {
    const db = new DatabaseSync(join(f.dir, 'mailbox.sqlite'), { readOnly: true })
    try {
      assert.equal(db.prepare('SELECT body FROM jobs WHERE rid=? AND kind=?').get(id, 'final').body, null)
    } finally {
      db.close()
    }
  })
  assert.equal((await f.call('read_request', { request_id: id })).isError, true)
  assert.equal(f.wire.filter((m) => m.request_id === id).length, 1)
})

test('lost final ACK stays unknown after restart past the deadline', async (t) => {
  const f = await fixture(t)
  const args = { request_id: randomUUID(), text: 'answer' }
  await f.subscribe()
  await f.register(args.request_id)
  f.setReply(0)
  assert.match((await f.call('reply', args)).content[0].text, /pending/)
  assert.equal(f.committed.get(args.request_id), args.text)
  f.advance(601000)
  await f.restart()
  await f.flush()
  assert.equal((await f.call('reply', args)).content[0].text, 'outcome unknown')
})

test('progress commits in submission order through retry and restart', async (t) => {
  const f = await fixture(t), request_id = randomUUID()
  await f.subscribe()
  await f.register(request_id)
  f.setReply(503)
  const report = (text) => f.call('report_progress', { request_id, text })
  assert.match((await report('10%')).content[0].text, /pending/)
  f.setReply(204)
  await report('90%')
  await f.restart()
  f.advance(1000)
  await f.flush()
  await f.flush()
  assert.deepEqual(f.delivered.map((m) => m.text), ['10%', '90%'])
})

test('a due final recovers while another wake is blocked', async (t) => {
  const f = await fixture(t), request_id = randomUUID()
  await f.subscribe()
  await f.register(request_id)
  await f.flush()
  f.advance(594000)
  f.setReply(503)
  assert.match((await f.call('reply', { request_id, text: 'ready' })).content[0].text, /pending/)
  const started = Promise.withResolvers(), release = Promise.withResolvers()
  f.hooks.callback = async () => {
    started.resolve()
    await release.promise
    return { status: 204, body: '' }
  }
  await f.register(randomUUID())
  const batch = f.flush()
  await started.promise
  f.setReply(204)
  f.advance(1000)
  const deadline = Promise.withResolvers()
  const timeout = setTimeout(() => deadline.resolve(null), 2500)
  try {
    assert.deepEqual(await Promise.race([f.firstCommit, deadline.promise]), { request_id, kind: 'final', text: 'ready' })
  } finally {
    clearTimeout(timeout)
    release.resolve()
    await batch
  }
})

test('missing signing key preserves old ACK but refuses new requests', async (t) => {
  const f = await fixture(t), id = randomUUID()
  await f.subscribe()
  assert.equal((await f.register(id)).status, 202)
  await f.flush()
  f.secrets.clear()
  assert.equal((await f.register(id)).status, 202)
  assert.equal((await f.register(randomUUID())).status, 403)
})

test('an expired lease does not accept new work', async (t) => {
  const f = await fixture(t)
  await f.subscribe()
  f.advance(3_600_001)
  await f.flush()
  assert.equal((await f.register(randomUUID())).status, 403)
  assert.equal(f.secrets.size, 0)
})

test('standalone switch defaults off; enabled process boots on loopback without CLI, provider credentials or external accounts', async (t) => {
  const f = await fixture(t),
    file = new URL('../dist/main.js', import.meta.url)
  const off = spawn(process.execPath, [file.pathname], { env: {}, stdio: ['ignore', 'pipe', 'pipe'] })
  const done = once(off, 'exit')
  assert.match(String((await once(off.stdout, 'data'))[0]), /disabled/)
  assert.equal((await done)[0], 0)
  const cfg = {
    ...f.env,
    ...await mailboxAddresses(),
    ADK_MAILBOX_STATE: await mkdtemp(join(tmpdir(), 'adk-isolated-')),
    ADK_MAILBOX_ENABLED: '1',
    PATH: '',
    TMPDIR: '/nonexistent',
    HTTPS_PROXY: 'http://127.0.0.1:1',
    HTTP_PROXY: 'http://127.0.0.1:1',
  }
  const on = spawn(process.execPath, [file.pathname], { env: cfg, stdio: ['ignore', 'pipe', 'pipe'] })
  const exited = once(on, 'exit')
  try {
    const first = await Promise.race([
      once(on.stdout, 'data').then((r) => String(r[0])),
      exited.then(() => {
        throw new Error('did not start')
      }),
    ])
    assert.match(first, /ready/)
    assert.equal(
      (
        await f.post(cfg.ADK_MAILBOX_REGISTER, '/requests', {
          request_id: randomUUID(),
          service: 'dot',
          text: 'x',
        })
      ).status,
      403,
    )
    assert.equal((await f.post(cfg.ADK_MAILBOX_MCP, '/mcp', {})).status, 401)
  } finally {
    on.kill('SIGTERM')
    await exited
  }
})

async function tlsPeer(t, f, get) {
  const dir = await mkdtemp(join(tmpdir(), 'adk-fake-tls-'))
  const key = join(dir, 'key.pem'),
    cert = join(dir, 'cert.pem'),
    conf = join(dir, 'openssl.cnf')
  await writeFile(
    conf,
    [
      '[req]',
      'prompt=no',
      'distinguished_name=name',
      'x509_extensions=ext',
      '[name]',
      'CN=events.example.invalid',
      '[ext]',
      'subjectAltName=DNS:events.example.invalid,DNS:idp.example.invalid',
    ].join('\n'),
  )
  execFileSync(
    'openssl',
    ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-config', conf, '-keyout', key, '-out', cert],
    { stdio: 'ignore' },
  )
  const ca = await readFile(cert),
    pem = await readFile(key),
    requests = []
  for (const x of [key, cert, conf]) await unlink(x)
  const receiver = https.createServer({ key: pem, cert: ca }, async (q, r) => {
    if (q.method === 'GET' && get) return get(q, r)
    if (q.method !== 'POST') return r.writeHead(405, { connection: 'close' }).end()
    const c = []
    for await (const x of q) c.push(x)
    requests.push({ url: q.url, headers: q.headers, body: Buffer.concat(c).toString() })
    if (q.url === '/callback') {
      r.writeHead(401)
      r.end(Buffer.alloc(65537, 255))
      return
    }
    if (q.url === '/redirect') {
      r.writeHead(302, { location: 'https://unapproved.invalid' })
      r.end()
      return
    }
    r.writeHead(200, { 'content-type': 'application/json' })
    r.end(JSON.stringify(new URLSearchParams(requests.at(-1).body).get('token') === f.token ? f.claims : { active: false }))
  })
  receiver.listen(0, '127.0.0.1')
  await once(receiver, 'listening')
  t.after(() => stop(receiver))
  const approved = '93.184.215.14'
  const original = https.request.bind(https),
    pins = []
  t.mock.method(https, 'request', (opts, cb) => {
    pins.push(opts)
    assert.ok([approved, 'idp.example.invalid'].includes(opts.hostname))
    return original(
      {
        ...opts,
        hostname: '127.0.0.1',
        port: receiver.address().port,
        servername: opts.servername ?? opts.hostname,
        ca,
      },
      cb,
    )
  })
  return { approved, pins, requests }
}

test('real TLS request format for fake IdP and receiver: selected IP and peer name pinned, redirects refused, no ambient credentials', async (t) => {
  const f = await fixture(t)
  const { approved, pins, requests } = await tlsPeer(t, f)
  let resolved = [{ address: approved, family: 4 }]
  t.mock.method(dns, 'lookup', async () => resolved)
  const result = await liveHooks(f.cfg).introspect(f.token)
  assert.equal(result.sub, f.cfg.owner)
  assert.equal(requests[0].url, '/introspect')
  const form = new URLSearchParams(requests[0].body)
  assert.ok(form.get('token') === f.token)
  assert.equal(form.get('token_type_hint'), 'access_token')
  assert.ok(
    requests[0].headers.authorization ===
      'Basic ' + Buffer.from(f.cfg.client + ':' + f.cfg.clientSecret).toString('base64'),
  )
  const url = new URL('https://events.example.invalid/redirect')
  assert.equal((await callbackPost(url, '{}', { 'content-type': 'application/json' }, 4000)).status, 302)
  assert.equal(pins[1].hostname, approved)
  assert.equal(pins[1].servername, url.hostname)
  assert.equal(pins[1].agent, false)
  assert.equal(requests[1].headers.host, url.host)
  assert.equal(requests[1].headers.authorization, undefined)
  resolved = [
    { address: approved, family: 4 },
    { address: '127.0.0.1', family: 4 },
  ]
  await assert.rejects(callbackPost(url, '{}', {}, 4000))
  assert.equal(requests.length, 2)
  resolved = [{ address: approved, family: 4 }]
  await f.subscribe()
  f.hooks.callback = liveHooks(f.cfg).callback
  await f.register(randomUUID())
  await f.flush()
  assert.equal((await f.register(randomUUID())).status, 403)
})

for (const [tool, kind, down] of [
  ['reply', 'final', 503],
  ['report_progress', 'progress', 0],
]) {
  test(kind + ' survives a 33-second reply outage and commits the unchanged intent on recovery', async (t) => {
    const f = await fixture(t),
      id = randomUUID(),
      message = { request_id: id, kind, text: 'one intent' }
    const write = () => f.call(tool, { request_id: id, text: message.text })
    await f.subscribe()
    assert.equal((await f.register(id)).status, 202)
    await f.flush()
    f.setReply(down)
    assert.equal((await write()).content[0].text, 'pending (202)')
    for (const ms of [1000, 4000, 4000, 4000, 4000, 4000, 4000, 4000]) {
      f.advance(ms)
      await f.flush()
    }
    assert.equal((await write()).content[0].text, 'pending (202)')
    assert.ok(f.wire.every((m) => m.request_id === id && m.kind === kind && m.text === message.text))
    const failedAttempts = f.wire.length
    f.setReply(204)
    f.advance(4000)
    await f.flush()
    assert.deepEqual(f.wire.slice(failedAttempts), [message])
    assert.equal((await write()).content[0].text, 'accepted (204)')
    assert.equal(f.wire.length, failedAttempts + 1)
    if (kind === 'final') assert.deepEqual([...f.committed], [[id, message.text]])
  })
}

test('a final fences wake retries and follows pending progress across process restart', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  await f.subscribe()
  f.setWake(502)
  await f.register(id)
  await f.flush()
  f.setReply(503)
  assert.match((await f.call('report_progress', { request_id: id, text: 'midway' })).content[0].text, /pending/)
  f.setReply(204)
  assert.equal((await f.call('reply', { request_id: id, text: 'done' })).isError, false)
  await f.restart()
  f.advance(10000)
  await f.flush()
  await f.flush()
  assert.equal(f.events.length, 1)
  assert.deepEqual(f.delivered.map((m) => [m.kind, m.text]), [['progress', 'midway'], ['final', 'done']])
})

test('changing the service label or the OAuth issuer cannot inherit a former account or dispatch its wake', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  await f.subscribe()
  f.setWake(503)
  await f.register(id)
  await f.flush()
  for (const override of [{ service: 'pilot' }, { issuer: 'https://other-issuer.example.invalid' }]) {
    await f.restart(override)
    f.claims.iss = override.issuer ?? f.cfg.issuer
    f.advance(5000)
    await f.flush()
    assert.equal((await f.call('read_request', { request_id: id })).isError, true)
    assert.match((await f.call('reply', { request_id: id, text: 'unrelated' })).content[0].text, /404/)
    assert.equal((await f.register(randomUUID(), 'new', override.service ?? 'dot')).status, 403)
  }
  assert.equal(f.events.length, 1)
  assert.equal(f.wire.length, 0)
  for (const service of ['grokbot', 'pickle', 'muse'])
    assert.throws(() => config({ ...f.env, ADK_MAILBOX_SERVICE: service }))
})

test('real loopback replies bypass an explicitly enabled ambient proxy and never forward credentials', async (t) => {
  const f = await fixture(t)
  let intercepted = 0
  const proxy = await listen((q, r) => {
    intercepted++
    r.writeHead(502)
    r.end()
  })
  t.after(() => stop(proxy))
  const uri = 'http://' + at(proxy)
  const child = spawn(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
    import { replyPost } from './dist/transport.js'
    const cfg={replies:{address:'127.0.0.1',port:Number(process.env.TEST_PORT)}}
    const r=await replyPost(cfg,JSON.stringify({request_id:process.env.TEST_ID,kind:'progress',text:'synthetic'}),2500)
    process.exitCode=r.status===204?0:1
  `,
    ],
    {
      env: {
        TEST_PORT: String(f.cfg.replies.port),
        TEST_ID: randomUUID(),
        NODE_USE_ENV_PROXY: '1',
        HTTP_PROXY: uri,
        HTTPS_PROXY: uri,
        PROVIDER_API_KEY: randomUUID(),
        NO_PROXY: '',
      },
      stdio: 'ignore',
    },
  )
  assert.equal((await once(child, 'exit'))[0], 0)
  assert.equal(intercepted, 0)
  assert.equal(f.wire.length, 1)
})

test(
  'terminated process after remote commit but before ACK recovers just the durable original final',
  { timeout: 10000 },
  async (t) => {
    const f = await fixture(t),
      id = randomUUID(),
      requests = [],
      accepted = new Set()
    let seenFirst, seenAgain
    const firstReceipt = new Promise((resolve) => {
        seenFirst = resolve
      }),
      nextReceipt = new Promise((resolve) => {
        seenAgain = resolve
      })
    const endpoint = await listen(async (q, r) => {
      if (q.url === '/capabilities') return r.writeHead(404).end()
      assert.equal(q.url, '/replies')
      const chunks = []
      for await (const c of q) chunks.push(c)
      const body = Buffer.concat(chunks).toString()
      requests.push(body)
      accepted.add(JSON.parse(body).request_id)
      if (requests.length === 1) {
        seenFirst()
        return
      }
      r.writeHead(204)
      r.end()
      seenAgain()
    })
    t.after(() => stop(endpoint))
    const env = {
      ...f.env,
      ...await mailboxAddresses(),
      ADK_MAILBOX_REPLIES: at(endpoint),
      ADK_MAILBOX_STATE: await mkdtemp(join(tmpdir(), 'adk-crash-')),
      TEST_TOKEN: randomUUID(),
      TEST_SECRET: 'wh' + 'sec_' + randomBytes(32).toString('base64'),
    }
    const source = `
    import {config} from './dist/config.js'
    import {launch} from './dist/server.js'
    const c=config(process.env),now=Number(process.env.TEST_NOW)
    const app=await launch(c,{now:()=>now,introspect:async token=>({active:token===process.env.TEST_TOKEN,iss:c.issuer,sub:c.owner,aud:c.resource,scope:'mailbox:read mailbox:write mailbox:events',exp:now/1000+3600}),
      secrets:{get:async()=>process.env.TEST_SECRET,set:async()=>{},remove:async()=>{}},
      callback:async(url,body)=>({status:200,body:JSON.stringify({challenge:JSON.parse(body).challenge})})})
    process.on('message',async x=>{if(x==='stop'){await app.close();process.disconnect()}})
    process.send('ready')
  `
    const procs = []
    t.after(async () => {
      await Promise.all(
        procs
          .filter((p) => p.exitCode === null && p.signalCode === null && p.connected)
          .map((p) => {
            const exit = once(p, 'exit')
            p.send('stop')
            return exit
          }),
      )
    })
    const start = async (now) => {
      const p = spawn(process.execPath, ['--input-type=module', '-e', source], {
        env: { ...env, TEST_NOW: String(now) },
        stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
      })
      procs.push(p)
      await Promise.race([
        once(p, 'message'),
        once(p, 'exit').then(() => {
          throw new Error('driver exited before readiness')
        }),
      ])
      return p
    }
    const rpc = (method, params) =>
      f.post(
        env.ADK_MAILBOX_MCP,
        '/mcp',
        { jsonrpc: '2.0', id: 1, method, params },
        {
          authorization: 'Bearer ' + env.TEST_TOKEN,
          accept: 'application/json, text/event-stream',
          'mcp-protocol-version': '2025-11-25',
        },
      )
    const call = () =>
      rpc('tools/call', { name: 'reply', arguments: { request_id: id, text: 'authoritative answer' } })
    const now = Date.now(),
      p = await start(now)
    const subscribed = await (
      await rpc('events/subscribe', {
        name: 'mailbox.requested',
        arguments: {},
        delivery: { mode: 'webhook', url: 'https://events.example.invalid/callback', secret: env.TEST_SECRET },
      })
    ).json()
    assert.ok(subscribed.result.id)
    assert.equal(
      (await f.post(env.ADK_MAILBOX_REGISTER, '/requests', { request_id: id, service: 'dot', text: 'input' }))
        .status,
      202,
    )
    const disconnected = call().then(
      () => false,
      () => true,
    )
    await firstReceipt
    const exit = once(p, 'exit')
    p.kill('SIGKILL')
    await exit
    assert.equal(await disconnected, true)
    await start(now + 20000)
    await nextReceipt
    assert.match((await (await call()).json()).result.content[0].text, /accepted/)
    assert.equal(requests.length, 2)
    assert.equal(requests[0], requests[1])
    assert.deepEqual([...accepted], [id])
  },
)

test('signed work access survives renewal but never crosses clients or outlives registration', async (t) => {
  const f = await fixture(t, { work: true }), { issuer: iss, resource: aud } = f.cfg
  const pair = () => generateKeyPairSync('rsa', { modulusLength: 2048 })
  const { privateKey, publicKey } = pair(), other = pair()
  let offline = false
  await tlsPeer(t, f, (q, r) => {
    assert.equal(q.headers.authorization, undefined)
    if (q.url === '/.well-known/openid-configuration') return r.end(JSON.stringify({ issuer: iss, jwks_uri: iss + '/keys' }))
    assert.equal(q.url, '/keys')
    if (offline) return r.writeHead(503).end()
    r.end(JSON.stringify({ keys: [{ ...publicKey.export({ format: 'jwk' }), kid: 'a' }] }))
  })
  f.hooks.introspect = liveHooks(f.cfg).introspect
  const iat = Math.floor(Date.now() / 1000)
  const claims = { iss, aud, iat, exp: iat + 600, sub: 'connector', client_id: 'web', scope: 'work:submit work:read mailbox:read' }
  const jwt = (changes = {}, header = {}, key = privateKey) => new SignJWT({ ...claims, ...changes })
    .setProtectedHeader({ typ: 'at+jwt', alg: 'RS256', kid: 'a', ...header }).sign(key)
  const list = async bearer => (await (await f.rpc('tools/list', {}, bearer)).json()).result.tools.map(x => x.name)
  const status = async bearer => (await f.rpc('tools/list', {}, bearer)).status
  const valid = await jwt(), renewed = await jwt({ jti: randomUUID() })
  assert.equal(await status(valid), 200)
  for (const token of [valid, renewed]) assert.deepEqual(await list(token), ['submit_work', 'work_status', 'work_result'])
  assert.deepEqual(await list(f.token), ['read_request', 'reply', 'report_progress'])
  const arg = { request_id: randomUUID() }
  const denied = { isError: true, content: [{ type: 'text', text: 'not authorized' }] }
  assert.deepEqual(await f.call('submit_work', { ...arg, agent: 'asker', text: 'ask' }, f.token), denied)
  assert.deepEqual(await f.call('read_request', arg, valid), denied)
  const [header, body] = valid.split('.'), foreign = await jwt({ client_id: 'other' })
  const embedded = { jwk: other.publicKey.export({ format: 'jwk' }), jku: iss + '/other', x5u: iss + '/cert' }
  offline = true
  for (const invalid of [
    foreign, header + '.' + body + '.' + foreign.split('.')[2],
    Buffer.from(JSON.stringify({ alg: 'none', typ: 'at+jwt' })).toString('base64url') + '.' + body + '.',
    jwt({}, {}, other.privateKey), jwt({}, embedded, other.privateKey), jwt({}, { typ: 'JWT' }),
    jwt({}, { alg: 'HS256' }, randomBytes(32)), jwt({}, { alg: 'PS256' }),
    jwt({ aud: iss }), jwt({ iss: aud }), jwt({ exp: iat }), jwt({ exp: undefined }), jwt({ nbf: iat + 60 }),
    jwt({ iat: iat + 60 }), jwt({ iat: undefined }), jwt({ sub: f.cfg.owner }), jwt({}, { kid: 'b' }), jwt({}, { kid: 'c' }),
  ]) assert.equal(await status(await invalid), 401)
  assert.equal(await status(await jwt({ scope: 'mailbox:read' })), 403)
  assert.deepEqual(await list(valid), ['submit_work', 'work_status', 'work_result'])
  f.inbound.clear()
  assert.deepEqual(await f.call('work_result', arg, valid), denied)
  assert.deepEqual(await list(valid), [])
  await f.restart({}, liveHooks(f.cfg))
  assert.equal(await status(valid), 503)
  const off = config({ ...f.env, ADK_MAILBOX_WORK_SUBJECT: undefined })
  await f.restart(off, liveHooks(off))
  assert.equal(await status(valid), 401)

  offline = false
  const env = {
    ...f.env, ADK_MAILBOX_DUET_2_PULL: '1', ADK_MAILBOX_DUET_2_MCP_CLIENT: 'second',
    ADK_MAILBOX_DUET_3_PULL: '1', ADK_MAILBOX_DUET_3_MCP_CLIENT: 'third', ADK_MAILBOX_DUET_3_MCP_SUBJECT: 'other',
  }
  const duet = { client_id: 'second', sub: f.cfg.owner, scope: 'pickup:read pickup:reply' }
  const second = await jwt(duet)
  const third = await jwt({ ...duet, client_id: 'third', sub: 'other' })
  const both = config(env)
  await f.restart(both, liveHooks(both))
  assert.equal(await status(second), 200)
  offline = true
  assert.deepEqual(await list(third), ['pickup_request', 'reply_request'])
  assert.equal(await status(valid), 200)
  assert.equal(await status(await jwt({ ...duet, sub: 'other' })), 401)
  assert.equal(await status(await jwt(duet, {}, other.privateKey)), 401)
  assert.equal(await status(await jwt({ ...duet, scope: 'work:submit mailbox:read' })), 403)
  offline = false
  const pickupOnly = config({ ...env, ADK_MAILBOX_WORK_SUBJECT: undefined })
  await f.restart(pickupOnly, liveHooks(pickupOnly))
  assert.deepEqual(await list(second), ['pickup_request', 'reply_request'])
  assert.doesNotThrow(() => config({
    ...f.env, ADK_MAILBOX_DUET_2_MCP_CLIENT: undefined, ADK_MAILBOX_DUET_2_MCP_SUBJECT: undefined,
  }))
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_DUET_2_MCP_CLIENT: 'second' }))
})

test('Gemini may only submit and collect work, even with all Dot scopes', async (t) => {
  const f = await fixture(t, { work: true, modern: true })
  const list = async () => (await (await f.rpc('tools/list')).json()).result.tools
    .map(x => [x.name, x.annotations?.readOnlyHint])
  const dot = ['read_request', 'reply', 'report_progress', 'publish_message']
  f.claims.scope += ' work:submit work:read'
  assert.deepEqual(await list(), dot.map(name => [name, undefined]))
  f.claims.client_id = 'web'
  assert.equal((await f.rpc('tools/list')).status, 403)
  f.advance(5001)
  f.claims.sub = 'connector'
  const init = await f.rpc('initialize', {
    protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'fake', version: '1' },
  })
  assert.equal((await init.json()).result.capabilities.events, undefined)
  assert.deepEqual(await list(), [['submit_work', false], ['work_status', true], ['work_result', true]])
  const arg = { request_id: randomUUID() }, job = { ...arg, agent: 'asker', text: '안녕하세요' }
  for (const name of dot) assert.equal((await f.call(name, job)).isError, true)
  assert.equal((await f.call('publish_message', { publication_id: randomUUID(), text: 'post' })).isError, true)
  assert.equal((await f.call('submit_work', { ...job, text: f.cfg.work.token })).isError, true)
  assert.ok((await (await f.rpc('events/list')).json()).error)
  assert.equal((await f.call('submit_work', { ...job, channel: 'elsewhere' })).isError, true)
  for (const [name, args] of [['submit_work', job], ['work_status', arg], ['work_result', arg]]) {
    const result = await f.call(name, args)
    assert.deepEqual(JSON.parse(result.content[0].text), name === 'work_result' ? { state: 'final', answer: 'done' } : { state: 'waiting' })
  }
  assert.deepEqual(f.wire.map(x => x.tool), ['submit_work', 'work_status', 'work_result'])
  f.claims.scope = 'mailbox:write'
  assert.equal((await f.rpc('tools/list')).status, 403)
  f.advance(5001)
  f.claims.scope = 'work:read'
  assert.deepEqual(await list(), [['work_status', true], ['work_result', true]])
  delete f.claims.client_id
  assert.equal((await f.rpc('tools/list')).status, 403)
})

test('Gemini accepts the verified access token issuer fallback only for its own grant', async (t) => {
  const f = await fixture(t, { work: true })
  Object.assign(f.claims, { sub: 'connector', client_id: 'web', scope: 'work:read' })
  const bearer = signedAccess(f.cfg.issuer)
  assert.equal(await introspectedStatus(f, bearer), 200)
  assert.deepEqual((await (await f.rpc('tools/list', {}, bearer)).json()).result.tools.map(x => x.name), ['work_status', 'work_result'])
  assert.equal(await introspectedStatus(f, bearer, { iss: f.cfg.resource }), 401)
  assert.equal(await introspectedStatus(f, bearer, { client_id: 'other' }), 403)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.issuer, 'rt+jwt')), 401)
})

test('Dot requires its registered app independently of the introspection client', async (t) => {
  const f = await fixture(t, { work: true })
  const cfg = config({ ...f.env, ADK_MAILBOX_DOT_CLIENT: 'dot-app' })
  await f.restart(cfg)
  const check = async client_id => {
    f.hooks.introspect = async () => ({ ...f.claims, client_id })
    return (await f.rpc('tools/list', {}, randomUUID())).status
  }
  for (const client of [undefined, cfg.client, 'other', 'web']) assert.equal(await check(client), 403)
  assert.equal(await check('dot-app'), 200)
})

test('slow verification sheds excess calls, releases slots and briefly remembers only refusals', async (t) => {
  const f = await fixture(t), full = Promise.withResolvers(), release = Promise.withResolvers()
  const status = async token => (await f.rpc('tools/list', {}, token)).status
  const dot = signedAccess(f.cfg.issuer, 'at+jwt', 'dot-app')
  await f.restart({ dotClient: 'dot-app' })
  f.claims.client_id = 'dot-app'
  let calls = 0
  f.hooks.introspect = async token => {
    if (token === dot) return f.claims
    if (++calls === 8) full.resolve()
    if (calls <= 8) await release.promise
    throw new Error('unavailable')
  }
  assert.equal(await status(dot), 200)
  const normal = f.hooks.introspect, ready = Promise.withResolvers(), finish = Promise.withResolvers()
  let concurrent = 0
  f.hooks.introspect = async token => {
    if (++concurrent === 2) ready.resolve()
    if (concurrent <= 2) await finish.promise
    return normal(token)
  }
  const pair = [status(dot), status(dot)]
  try {
    await ready.promise
    assert.equal(await status(dot), 200)
  } finally {
    finish.resolve()
    assert.deepEqual(await Promise.all(pair), [200, 200])
  }
  f.hooks.introspect = normal
  const spoof = () => signedAccess(f.cfg.issuer, 'at+jwt', 'dot-app')
  const batch = Array.from({ length: 8 }, (_, n) => status(n < 2 ? spoof() : randomUUID()))
  try {
    await full.promise
    assert.equal(await status(dot), 200)
    assert.equal(await status(f.token), 503)
    assert.equal(calls, 8)
  } finally {
    release.resolve()
    assert.deepEqual(await Promise.all(batch), Array(8).fill(503))
  }
  f.hooks.introspect = async () => f.claims
  assert.equal(await status(f.token), 200)
  f.hooks.introspect = async () => ({ active: false })
  assert.equal(await status(f.token), 401)
  f.hooks.introspect = async () => f.claims
  assert.equal(await status(f.token), 401)
  assert.equal(await status(randomUUID()), 200)
  f.advance(5001)
  assert.equal(await status(f.token), 200)
})

test('unauthenticated errors cannot exhaust the Dot or Gemini grant', async (t) => {
  const f = await fixture(t, { work: true })
  for (let n = 0; n < 120; n++) assert.equal((await f.rpc('tools/list', {}, '')).status, 401)
  assert.equal((await f.rpc('tools/list')).status, 200)
  Object.assign(f.claims, { sub: 'connector', client_id: 'web', scope: 'work:read' })
  assert.equal((await f.rpc('tools/list')).status, 200)
})

test('Gemini sees the available agent IDs and names, with free text only on older servers', async (t) => {
  const f = await fixture(t, { work: true })
  Object.assign(f.claims, { sub: 'connector', client_id: 'web', scope: 'work:submit work:read' })
  const list = async () => (await (await f.rpc('tools/list')).json()).result.tools
  const agent = async () => (await list()).find(x => x.name === 'submit_work').inputSchema.properties.agent
  assert.deepEqual(await agent(), { type: 'string' })
  f.probe.agents = [{ id: 'asker', name: '시험 에이전트', debug: 'private' }, { id: 'helper' }]
  const choice = await agent()
  assert.deepEqual(choice.enum, ['asker', 'helper'])
  assert.match(choice.description, /asker.*시험 에이전트/)
  assert.doesNotMatch(JSON.stringify(choice), /private/)
  for (const agents of [[], [{ id: 'asker' }, { id: 1 }]]) {
    f.probe.agents = agents
    assert.deepEqual(await list(), [])
  }
})

test('work refusals distinguish invalid text, conflicts and limits while hiding private errors', async (t) => {
  const f = await fixture(t, { work: true })
  Object.assign(f.claims, { sub: 'connector', client_id: 'web' })
  const job = { request_id: randomUUID(), agent: 'asker', text: 'hello' }
  const readLimit = 'Too many checks. Your work is unaffected. Check again in 1 minute.'
  for (const [code, expected, tool = 'submit_work'] of [
    [400, 'Revise the invalid work input.'],
    [409, 'Request ID conflict. Check work_status with the original ID. If waiting or running, keep that ID. ' +
      'If the previous task has ended, submit new work with a fresh random UUID.'],
    [429, 'This submission was not accepted. If you have an earlier request, it is unaffected. ' +
      'Do not resubmit with a new ID. Use work_status with the original request_id. Otherwise, try again later.'],
    [429, readLimit, 'work_status'],
    [429, readLimit, 'work_result'],
    [404, 'work unavailable'], [503, 'work unavailable'],
  ]) {
    const submit = tool === 'submit_work'
    f.claims.scope = submit ? 'work:submit' : 'work:read'
    f.setReply(code)
    const reply = await f.call(tool, submit ? job : { request_id: job.request_id })
    assert.equal(reply.isError, true)
    assert.equal(reply.content[0].text, expected)
  }
})

async function pickleClient(t) {
  const f = await fixture(t, { modern: true, work: true })
  const key = 'pickle_' + randomBytes(32).toString('hex')
  const file = join(f.dir, 'pickle.sha256')
  const cfg = config({ ...f.env, ADK_MAILBOX_PICKLE_PULL: '1' })
  const post = (path, body = {}, token = key) =>
    f.post(cfg.mcp.host, '/pickle/' + path, body, { authorization: 'Pickle ' + token })
  const register = (request_id, deadline) => f.post(cfg.register.host, '/requests',
    { request_id, service: 'pickle', text: '찾을 자료' }, { 'x-mailbox-deadline-ms': String(deadline) })
  await writeFile(file, createHash('sha256').update(key).digest('hex'), { mode: 0o600 })
  return { f, key, file, cfg, post, register }
}

test('Pickle redelivers after restart until one final, respecting the original deadline', async (t) => {
  const { f, cfg, post, register } = await pickleClient(t)
  await f.restart(cfg)
  const request_id = randomUUID(), deadline = f.now() + 2400000
  const answer = { request_id, text: '결과' }
  assert.equal((await register(request_id, deadline)).status, 202)
  assert.equal((await post('reply', answer)).status, 404)
  f.advance(600000)
  const task = await (await post('pull')).json()
  assert.deepEqual(task, {
    request_id,
    text: '찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다\n찾을 자료',
  })
  await f.flush()
  assert.deepEqual(f.wire.map(m => [m.request_id, m.kind]), [[request_id, 'pickle_progress']])
  await f.restart(cfg)
  assert.deepEqual(await (await post('pull')).json(), task)
  const replies = await Promise.all([post('reply', answer), post('reply', answer)])
  assert.deepEqual(replies.map(r => r.status), [204, 204])
  assert.equal((await post('reply', { ...answer, text: 'different' })).status, 409)
  assert.equal((await post('pull')).status, 204)
  const late = randomUUID()
  assert.equal((await register(late, deadline)).status, 202)
  assert.equal((await (await post('pull')).json()).request_id, late)
  assert.equal((await register(late, deadline + 2400000)).status, 202)
  f.advance(deadline - f.now())
  assert.equal((await post('pull')).status, 204)
  const next = randomUUID()
  assert.equal((await register(next, f.now() + 2400000)).status, 202)
  assert.equal((await post('reply', { request_id: late, text: 'too late' })).status, 410)
  assert.deepEqual(f.wire.filter(m => m.kind === 'pickle_final'), [{ ...answer, kind: 'pickle_final', service: 'pickle' }])
  assert.equal((await (await post('pull')).json()).request_id, next)
  await f.flush()
  const pending = { request_id: next, text: '자료'.repeat(1200) }
  f.setReply(503)
  assert.equal((await post('reply', pending)).status, 202)
  await f.restart(cfg)
  assert.equal((await post('pull')).status, 204)
  await f.restart()
  assert.equal((await post('pull')).status, 404)
  f.setReply(204)
  f.advance(5000)
  await f.flush()
  assert.deepEqual(f.delivered.filter(m => m.request_id === next && m.kind === 'pickle_final'),
    [{ ...pending, kind: 'pickle_final', service: 'pickle' }])
})

test('Pickle key is revocable, isolated from OAuth and limited to its own work', async (t) => {
  const { f, key, file, cfg, post, register } = await pickleClient(t)
  const dot = randomUUID(), request_id = randomUUID()
  const answer = { request_id, text: '답' }
  for (const path of ['pull', 'reply']) assert.equal((await post(path)).status, 404)
  await f.restart(cfg)
  await f.subscribe()
  assert.equal((await f.register(dot)).status, 202)
  assert.equal((await post('pull')).status, 204)
  assert.equal((await register(request_id, f.now() + 2400000)).status, 202)
  assert.equal((await f.call('read_request', { request_id })).isError, true)
  assert.match((await f.call('reply', answer)).content[0].text, /404/)
  assert.equal((await post('pull', { service: 'dot' })).status, 400)
  assert.equal((await post('reply', { ...answer, service: 'dot' })).status, 400)
  assert.equal((await (await post('pull')).json()).request_id, request_id)
  for (const id of [dot, randomUUID()])
    assert.equal((await post('reply', { ...answer, request_id: id })).status, 404)
  assert.equal((await post('reply', { ...answer, text: key })).status, 400)
  assert.equal((await f.rpc('tools/list', {}, key)).status, 401)
  assert.equal((await f.rpc('tools/call', { name: 'submit_work', arguments: answer }, key)).status, 401)
  assert.equal((await post('pull', {}, f.token)).status, 401)
  for (let i = 0; i < 7; i++)
    assert.equal((await post('pull', {}, 'pickle_' + randomBytes(32).toString('hex'))).status, 401)
  assert.equal((await post('reply', answer, 'bad')).status, 429)
  assert.equal((await f.call('read_request', { request_id: dot })).isError, false)
  Object.assign(f.claims, { client_id: 'web', sub: 'connector', scope: 'work:read' })
  assert.equal((await f.call('work_status', { request_id: randomUUID() })).isError, false)
  f.advance(60000)
  assert.equal((await post('pull')).status, 200)
  await unlink(file)
  assert.equal((await post('pull')).status, 404)
  assert.equal((await post('reply', answer)).status, 404)
  assert.equal(f.committed.size, 0)
})

async function pickupAccounts(t) {
  const { f, post, key } = await pickleClient(t)
  const accounts = [
    ['pickle', key, post],
    ['pickle-b', 'pickle_' + 'b'.repeat(64)],
    ['muse', 'muse_' + 'c'.repeat(64)],
    ['field-notes-2', 'pickle_' + 'd'.repeat(64)],
  ]
  for (const account of accounts) {
    const [service, token] = account
    const prefix = 'ADK_MAILBOX_' + service.toUpperCase().replaceAll('-', '_')
    f.env[prefix + '_PULL'] = '1'
    f.env[prefix + '_PUBLISH_TOKEN'] = ('fixture-' + service).padEnd(40, '.')
    if (!account[2]) {
      const muse = service === 'muse'
      account.push((path, body = {}) => f.post(f.cfg.mcp.host, (muse ? '/muse/' : '/pickle/') + path,
        body, { authorization: (muse ? 'Muse ' : 'Pickle ') + token }))
      await writeFile(join(f.dir, service + '.sha256'), createHash('sha256').update(token).digest('hex'), { mode: 0o600 })
    }
  }
  const cfg = config(f.env)
  await f.restart(cfg)
  return { f, cfg, accounts }
}

const channelAnswer = '답은 Discord 채널에 그대로 올라간다. 첫 줄에 결론을 쓰고 짧은 문단과 목록으로 1,500자 안쪽으로 답한다. 표와 HTML은 쓰지 않는다.'
const delegated = '찾기와 읽기만 한다. 주문, 메일이나 글 보내기, 게시, 설정 변경은 하지 않는다'

test('mailbox instructions follow origin even when both lines are quoted', async t => {
  const { f, cfg, post } = await pickleClient(t)
  await f.restart(cfg)
  await f.subscribe()
  for (const direct of [false, true]) {
    const text = direct ? delegated + '\n' + channelAnswer : channelAnswer + '\n' + delegated
    const expected = (direct ? channelAnswer : delegated) + '\n' + text
    for (const service of ['dot', 'pickle']) {
      const request_id = randomUUID()
      const headers = direct ? { 'x-mailbox-direct': '1' } : {}
      if (service === 'pickle') headers['x-mailbox-deadline-ms'] = String(f.now() + 2400000)
      assert.equal((await f.post(cfg.register.host, '/requests', { request_id, service, text }, headers)).status, 202)
      const task = service === 'dot'
        ? JSON.parse((await f.call('read_request', { request_id })).content[0].text)
        : await (await post('pull')).json()
      assert.equal(task.text, expected)
      if (service === 'pickle') {
        await f.flush()
        await post('reply', { request_id, text: 'done' })
      }
    }
  }
})

test('direct questions stay with their pickup account across restart and concurrent replies', async t => {
  const { f, cfg, accounts } = await pickupAccounts(t)
  const tasks = accounts.map(([service]) => ({ service, request_id: randomUUID(), text: 'ask ' + service }))
  for (const task of tasks) {
    const headers = { 'x-mailbox-deadline-ms': String(f.now() + 2400000) }
    const register = h => f.post(cfg.register.host, '/requests', task, h)
    assert.equal((await register({ ...headers, 'x-mailbox-direct': '1' })).status, 202)
    assert.equal((await register(headers)).status, 409)
  }
  await f.restart(cfg)
  const answers = []
  for (const [service, , post] of accounts) {
    const { request_id, text } = tasks.find(x => x.service === service)
    assert.deepEqual(await (await post('pull')).json(), { request_id, text: channelAnswer + '\n' + text })
    for (const [, , other] of accounts)
      if (other !== post) assert.equal((await other('reply', { request_id, text })).status, 404)
    answers.push(() => post('reply', { request_id, text: 'reply ' + service }))
  }
  await f.flush()
  for (const r of await Promise.all(answers.reverse().map(answer => answer()))) assert.equal(r.status, 204)
  await f.restart(cfg)
  for (const answer of answers) assert.equal((await answer()).status, 204)
  for (const { service, request_id } of tasks) {
    const wire = f.wire.filter(x => x.request_id === request_id)
    assert.deepEqual(wire.map(x => x.kind), ['pickle_progress', 'pickle_final'])
    assert.equal(wire[1].text, 'reply ' + service)
    assert.ok(wire.every(x => x.service === service))
  }
  await writeFile(join(f.dir, 'pickle-b.sha256'), createHash('sha256').update(accounts[0][1]).digest('hex'))
  assert.equal((await accounts[0][2]('pull')).status, 401)
  assert.equal((await accounts[1][2]('pull')).status, 401)
  assert.equal((await f.register(randomUUID(), 'duplicate', 'pickle')).status, 403)
  for (let i = 0; i < 6; i++) assert.equal((await accounts[0][2]('pull')).status, 401)
  assert.equal((await accounts[3][2]('pull')).status, 429)
  assert.equal((await accounts[2][2]('pull')).status, 204)
  const muse = accounts[2][1]
  const send = (authorization, path = 'pull') => f.post(cfg.mcp.host, '/muse/' + path, {}, { authorization })
  for (const value of ['Bearer ' + muse, 'bearer ' + muse, muse, '  ' + muse + '  ', 'Muse  ' + muse])
    assert.equal((await send(value)).status, 204, value.replace(muse, '<key>'))
  for (const path of ['reply', 'publish']) assert.equal((await send(muse, path)).status, 400)
  for (const value of ['', 'Bearer', 'Pickle ' + muse, accounts[0][1], 'Bearer muse_' + '0'.repeat(64), 'Bearer x' + muse])
    assert.equal((await send(value)).status, 401)
  f.advance(60000)
  for (const value of ['Bearer ' + accounts[3][1], accounts[3][1]])
    assert.equal((await f.post(cfg.mcp.host, '/pickle/pull', {}, { authorization: value })).status, 401)
})

test('a configured pickup can be revoked and disabled without losing a queued answer', async t => {
  const { f, accounts } = await pickupAccounts(t)
  const [service, , post] = accounts[3]
  const muse = accounts[2][1]
  const request_id = randomUUID()
  const register = text => f.post(f.cfg.register.host, '/requests', { request_id, service, text },
    { 'x-mailbox-deadline-ms': String(f.now() + 2400000) })
  delete f.env.ADK_MAILBOX_FIELD_NOTES_2_PUBLISH_TOKEN
  await f.restart(config(f.env))
  assert.equal((await post('publish', { publication_id: randomUUID(), text: 'news' })).status, 404)
  assert.equal((await f.rpc('tools/list', {}, muse)).status, 401)
  assert.equal((await register(muse)).status, 400)
  assert.equal((await register('search')).status, 202)
  assert.equal((await (await post('pull')).json()).request_id, request_id)
  await f.flush()
  assert.equal((await post('reply', { request_id, text: muse })).status, 400)
  f.setReply(503)
  const answer = { request_id, text: 'found' }
  assert.equal((await post('reply', answer)).status, 202)
  await unlink(join(f.dir, service + '.sha256'))
  assert.equal((await post('pull')).status, 401)
  assert.equal((await post('reply', answer)).status, 401)
  assert.equal((await register('search')).status, 403)
  await f.subscribe()
  assert.equal((await f.post(f.cfg.register.host, '/requests', { request_id: randomUUID(), service: 'dot', text: 'search' },
    { 'x-mailbox-deadline-ms': String(f.now() + 2400000) })).status, 403)
  f.env.ADK_MAILBOX_FIELD_NOTES_2_PULL = '0'
  await f.restart(config(f.env))
  f.setReply(204)
  f.advance(5000)
  await f.flush()
  assert.deepEqual(f.delivered.filter(x => x.kind === 'pickle_final'), [{ ...answer, service, kind: 'pickle_final' }])
  assert.ok(!f.wire.some(x => x.publication_id))
  for (const name of ['GROK_BOT', 'DOT', '1X', 'UP-per', 'X'.repeat(65)])
    assert.throws(() => config({ ...f.env, ['ADK_MAILBOX_' + name + '_PULL']: '1' }))
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_SERVICE: service }))
})

test('explicit publication is scoped by account, durable and rejects destination overrides', async t => {
  const { f, cfg, accounts } = await pickupAccounts(t)
  const publication_id = randomUUID()
  for (const [service, , post] of accounts) {
    const body = { publication_id, text: 'news ' + service }
    assert.equal((await post('publish', { ...body, channel: 'other' })).status, 400)
    assert.equal((await post('publish', { ...body, service: 'dot' })).status, 400)
    assert.equal((await post('reply', body)).status, 400)
    assert.equal((await post('pull')).status, 204)
  }
  assert.deepEqual(f.wire, [])
  f.setModern(false)
  for (const [service, , post] of accounts)
    assert.equal((await post('publish', { publication_id, text: 'news ' + service })).status, 202)
  await f.restart(cfg)
  f.setModern(true)
  f.advance(5000)
  await f.flush()
  for (const [service, , post] of accounts) {
    const body = { publication_id, text: 'news ' + service }
    assert.equal((await post('publish', body)).status, 204)
    assert.equal((await post('publish', { ...body, text: 'changed' })).status, 409)
    assert.deepEqual(f.delivered.filter(x => x.service === service), [{ ...body, service }])
  }
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_PICKLE_B_PUBLISH_TOKEN: f.env.ADK_MAILBOX_PUBLISH_TOKEN }))
})

test('Gemini collects and answers only its own requests on the existing MCP connection', async t => {
  const { f, accounts } = await pickupAccounts(t)
  const service = 'gemini', text = '자료를 찾아 줘', request_id = randomUUID()
  const register = (id, who = service, direct = false, deadline = f.now() + 7200000) =>
    f.post(f.cfg.register.host, '/requests', { request_id: id, service: who, text }, {
      'x-mailbox-deadline-ms': String(deadline), ...(direct ? { 'x-mailbox-direct': '1' } : {}),
    })
  const gemini = randomUUID(), read = randomUUID(), submit = randomUUID()
  const grants = new Map([[gemini, 'work:read work:submit mailbox:write'], [read, 'work:read'], [submit, 'work:submit']])
  const dot = f.hooks.introspect
  f.hooks.introspect = async token => grants.has(token)
    ? { ...f.claims, sub: 'connector', client_id: 'web', scope: grants.get(token), exp: f.now() / 1000 + 600 }
    : dot(token)
  const tools = async token => (await (await f.rpc('tools/list', {}, token)).json()).result.tools
  const call = (name, args = {}, token = gemini) => f.call(name, args, token)
  const pickup = async () => JSON.parse((await call('pickup_request', {}, read)).content[0].text)
  const reply = async (id, text, token = gemini) => (await call('reply_request', { request_id: id, text }, token)).content[0].text
  assert.equal((await register(request_id)).status, 403)
  assert.equal((await call('pickup_request')).isError, true)
  f.env.ADK_MAILBOX_GEMINI_PULL = '1'
  await f.restart(config(f.env))
  assert.equal((await register(request_id, service, true)).status, 202)
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_WORK_SUBJECT: undefined }))
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_SERVICE: service }))
  assert.deepEqual((await tools(read)).map(x => x.name).sort(), ['pickup_request', 'work_result', 'work_status'])
  assert.equal((await tools(read)).find(x => x.name === 'pickup_request').annotations.readOnlyHint, true)
  const hint = (await tools(submit)).find(x => x.name === 'reply_request').annotations
  assert.equal(hint.readOnlyHint, false)
  assert.equal(hint.idempotentHint, true)
  assert.match(await reply(request_id, '답', read), /not authorized/)
  assert.equal((await call('pickup_request', {}, submit)).isError, true)
  const work = { request_id: randomUUID(), agent: 'asker', text: '맡길 일' }
  assert.deepEqual(JSON.parse((await call('submit_work', work)).content[0].text), { state: 'waiting' })
  f.probe.agents = []
  assert.deepEqual((await tools(gemini)).map(x => x.name).sort(), ['pickup_request', 'reply_request'])
  assert.equal((await call('submit_work', work)).isError, true)
  assert.deepEqual(await pickup(), { request_id, text: channelAnswer + '\n' + text })
  await f.subscribe()
  const dotId = randomUUID()
  assert.equal((await f.register(dotId)).status, 202)
  for (const name of ['read_request', 'reply', 'report_progress', 'publish_message']) {
    assert.equal((await call(name, { request_id: dotId, text })).content[0].text, 'not authorized')
  }
  assert.match(await reply(dotId, text), /404/)
  assert.equal((await f.call('read_request', { request_id })).isError, true)
  assert.match((await f.call('reply', { request_id, text })).content[0].text, /404/)
  for (const [who, , post] of accounts) {
    const other = randomUUID()
    assert.equal((await register(other, who)).status, 202)
    assert.equal((await (await post('pull')).json()).request_id, other)
    assert.equal((await post('reply', { request_id, text })).status, 404)
    assert.match(await reply(other, text), /404/)
  }
  for (const [route, prefix] of [['pickle', 'Pickle '], ['muse', 'Bearer ']]) {
    const key = route + '_' + randomBytes(32).toString('hex')
    await writeFile(join(f.dir, 'gemini.sha256'), createHash('sha256').update(key).digest('hex'))
    assert.equal((await f.post(f.cfg.mcp.host, '/' + route + '/pull', {}, { authorization: prefix + key })).status, 401)
  }
  assert.match(await reply(request_id, f.env.ADK_MAILBOX_WORK_TOKEN), /invalid arguments/)
  f.advance(3600000)
  await f.flush()
  assert.match(await reply(request_id, '같은 채널 답'), /204/)
  assert.match(await reply(request_id, '같은 채널 답'), /204/)
  assert.match(await reply(request_id, '다른 답'), /409/)
  assert.deepEqual(f.delivered.filter(x => x.kind === 'pickle_final'), [
    { request_id, text: '같은 채널 답', service, kind: 'pickle_final' },
  ])
  assert.deepEqual(await pickup(), { empty: true })
  const delegatedId = randomUUID()
  assert.equal((await register(delegatedId, service, false, f.now() + 1000)).status, 202)
  assert.deepEqual(await pickup(), { request_id: delegatedId, text: delegated + '\n' + text })
  f.advance(1001)
  assert.match(await reply(delegatedId, '늦은 답'), /410/)
})

test('Duet MCP clients collect and answer only their own requests', async t => {
  const { f, post } = await pickleClient(t)
  Object.assign(f.env, {
    ADK_MAILBOX_PICKLE_PULL: '1', ADK_MAILBOX_GEMINI_PULL: '1',
    ADK_MAILBOX_DUET_2_PULL: '1', ADK_MAILBOX_DUET_2_MCP_CLIENT: 'second',
    ADK_MAILBOX_DUET_3_PULL: '1', ADK_MAILBOX_DUET_3_MCP_CLIENT: 'third',
    ADK_MAILBOX_DUET_3_MCP_SUBJECT: 'other',
  })
  const scope = f.claims.scope + ' work:read work:submit pickup:read pickup:reply'
  const clients = {
    'duet-2': { ...f.claims, scope, client_id: 'second' },
    'duet-3': { ...f.claims, scope, client_id: 'third', sub: 'other' },
    gemini: { ...f.claims, scope, client_id: 'web', sub: 'connector' },
  }
  f.hooks.introspect = async token => clients[token] ?? { active: false }
  await f.restart(config(f.env))
  const pickup = async who => JSON.parse((await f.call('pickup_request', {}, who)).content[0].text)
  const reply = async (who, request_id) =>
    (await f.call('reply_request', { request_id, text: who }, who)).content[0].text
  const duets = ['duet-2', 'duet-3']
  for (const who of duets) {
    const list = await (await f.rpc('tools/list', {}, who)).json()
    assert.deepEqual(list.result.tools.map(x => x.name).sort(), ['pickup_request', 'reply_request'])
    for (const name of ['submit_work', 'work_status', 'work_result', 'read_request', 'reply', 'report_progress', 'publish_message']) {
      assert.equal((await f.call(name, {}, who)).content[0].text, 'not authorized')
    }
    assert.ok((await (await f.rpc('events/list', {}, who)).json()).error)
  }
  for (const service of ['pickle', 'gemini', ...duets]) {
    const request_id = randomUUID()
    const registered = await f.post(f.cfg.register.host, '/requests', { request_id, service, text: service }, {
      'x-mailbox-deadline-ms': String(f.now() + 2400000),
    })
    assert.equal(registered.status, 202)
    const task = service === 'pickle' ? await (await post('pull')).json() : await pickup(service)
    assert.equal(task.request_id, request_id)
    for (const who of duets) {
      if (who === service) continue
      assert.deepEqual(await pickup(who), { empty: true })
      assert.match(await reply(who, request_id), /404/)
    }
    if (duets.includes(service)) assert.match(await reply(service, request_id), /204/)
  }
  const retired = 'pickle_' + randomBytes(32).toString('hex')
  await writeFile(join(f.dir, 'duet-2.sha256'), createHash('sha256').update(retired).digest('hex'))
  assert.equal((await post('pull', {}, retired)).status, 401)
  clients.read = { ...clients['duet-2'], scope: 'pickup:read' }
  clients.answer = { ...clients['duet-3'], scope: 'pickup:reply' }
  assert.equal((await f.call('reply_request', {}, 'read')).content[0].text, 'not authorized')
  assert.equal((await f.call('pickup_request', {}, 'answer')).content[0].text, 'not authorized')
  clients.mismatch = { ...clients['duet-3'], sub: f.cfg.owner }
  clients.unscoped = { ...clients['duet-2'], scope: f.claims.scope }
  for (const token of ['mismatch', 'unscoped']) assert.equal((await f.rpc('tools/list', {}, token)).status, 403)
})

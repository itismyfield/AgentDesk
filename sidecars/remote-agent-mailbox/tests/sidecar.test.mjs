import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import { once } from 'node:events'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rename, writeFile, unlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { DatabaseSync } from 'node:sqlite'
import { join } from 'node:path'
import { execFileSync, spawn } from 'node:child_process'
import https from 'node:https'
import dns from 'node:dns/promises'
import { publicAddress, callbackUrl, callbackPost, liveHooks } from '../dist/transport.js'
import { generateKeyPairSync, randomBytes, randomUUID, sign } from 'node:crypto'
import { Webhook } from 'standardwebhooks'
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
async function until(check, message) {
  for (let i = 0; i < 400; i++) {
    const value = await check()
    if (value) return value
    await new Promise((resolve) => setTimeout(resolve, 25))
  }
  assert.fail(message)
}
async function extraServices() {
  const home = await mkdtemp(join(tmpdir(), 'adk-oheasy-')),
    bin = join(home, 'fake-oheasy'),
    key = 'routine-' + randomUUID()
  await writeFile(
    bin,
    `#!${process.execPath}
const fs = require('node:fs'), path = require('node:path')
const home = process.env.OHEASY_HOME, argv = process.argv.slice(2)
fs.appendFileSync(path.join(home, 'calls.jsonl'), JSON.stringify({ argv, env: process.env, pid: process.pid }) + '\\n')
if (argv[0] === 'send') {
  if (fs.existsSync(path.join(home, 'hang'))) setInterval(() => {}, 1000)
  else console.log(JSON.stringify({ sent: true, status: 200 }))
} else {
  const file = path.join(home, 'wait.json')
  setInterval(() => {
    if (!fs.existsSync(file)) return
    const result = fs.readFileSync(file, 'utf8')
    fs.unlinkSync(file)
    console.log(result)
    process.exit(0)
  }, 10)
}
`,
    { mode: 0o700 },
  )
  const calls = async () => {
    const log = join(home, 'calls.jsonl')
    return existsSync(log) ? (await readFile(log, 'utf8')).trim().split('\n').map((line) => JSON.parse(line)) : []
  }
  return {
    key,
    home,
    calls,
    count: async (command) => (await calls()).filter(({ argv }) => argv[0] === command).length,
    answer: async (status, ...texts) => {
      const file = join(home, 'wait.json')
      await writeFile(file + '.new', JSON.stringify({ status, replies: texts.map((text) => ({ kind: 'reply', text })) }))
      await rename(file + '.new', file)
    },
    taken: () => !existsSync(join(home, 'wait.json')),
    env: {
      ADK_MAILBOX_GROK_URL: 'https://routine.example.invalid/hooks/private-route',
      ADK_MAILBOX_GROK_KEY: key,
      ADK_MAILBOX_GROK_OWNER: 'test-subject',
      ADK_MAILBOX_GROK_CLIENT_ID: 'grok-client',
      ADK_MAILBOX_PICKLE_BIN: bin,
      ADK_MAILBOX_PICKLE_HOME: home,
    },
  }
}
async function fixture(t, { version = '2025-11-25', verificationMs = 0, extraEnv = {} } = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'adk-sidecar-'))
  let now = Date.now(),
    wire = [],
    events = [],
    committed = new Map(),
    mode = 204
  const firstCommit = Promise.withResolvers()
  const delivered = []
  const replies = await listen(async (req, res) => {
    const chunks = []
    for await (const c of req) chunks.push(c)
    assert.equal(req.url, '/replies')
    assert.equal(req.headers.authorization, undefined)
    const m = JSON.parse(Buffer.concat(chunks))
    wire.push(m)
    if (mode === 204 || mode === 0) {
      delivered.push(m)
      if (m.kind === 'final' && !committed.has(m.request_id)) {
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
    ADK_MAILBOX_KEY: randomBytes(32).toString('base64'),
    ADK_MAILBOX_RESOURCE: 'https://mailbox.example.invalid/mcp',
    ADK_MAILBOX_ISSUER: 'https://idp.example.invalid',
    ADK_MAILBOX_INTROSPECTION: 'https://idp.example.invalid/introspect',
    ADK_MAILBOX_CLIENT: 'test-client',
    ADK_MAILBOX_CLIENT_SECRET: randomUUID(),
    ADK_MAILBOX_OWNER: 'test-subject',
    ADK_MAILBOX_CALLBACK_ORIGIN: 'https://events.example.invalid',
    ...extraEnv,
  }
  const cfg = config(env)
  const secrets = new Map()
  const claims = {
    active: true,
    iss: cfg.issuer,
    sub: cfg.owner,
    aud: cfg.resource,
    exp: Math.floor(now / 1000) + 3600,
    scope: 'mailbox:read mailbox:write mailbox:events',
  }
  const grokToken = randomBytes(24).toString('hex'),
    routines = []
  let routineStatus = 200
  let wakeStatus = 204,
    currentSecret = secret,
    challenges = 0,
    goodEcho = true
  const hooks = {
    now: () => now,
    introspect: async (tok) =>
      tok === token
        ? claims
        : tok === grokToken
          ? { ...claims, client_id: extraEnv.ADK_MAILBOX_GROK_CLIENT_ID }
          : { active: false },
    routine: async (url, body, headers) => {
      routines.push({ url, body, headers })
      if (routineStatus === 0) throw new Error('timeout')
      return { status: routineStatus, body: '' }
    },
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
    grokToken,
    routines,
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
    restart: async (overrides = {}) => {
      await app.close()
      app = await launch({ ...cfg, ...overrides }, hooks)
    },
    advance: (ms) => {
      now += ms
    },
    setReply: (status) => {
      mode = status
    },
    setRoutine: (status) => {
      routineStatus = status
    },
    setWake: (status) => {
      wakeStatus = status
    },
  }
}

test('authorized request, read and concurrent identical finals commit the original ID exactly once', async (t) => {
  const f = await fixture(t),
    id = randomUUID()
  assert.equal((await f.rpc('tools/list', {}, '')).status, 401)
  const initialized = await (
    await f.rpc('initialize', {
      protocolVersion: '2025-11-25',
      capabilities: {},
      clientInfo: { name: 'fake', version: '1' },
    })
  ).json()
  assert.deepEqual(initialized.result.capabilities.events, {})
  assert.deepEqual((await (await f.rpc('tools/list')).json()).result.tools.map((x) => x.name).sort(), [
    'read_request',
    'reply',
    'report_progress',
  ])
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
  assert.deepEqual(f.wire, [{ request_id: id, kind: 'final', text: 'done' }])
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
  for (const service of ['dot', 'grokbot', 'pickle', 'muse'])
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
  const f = await fixture(t),
    id = randomUUID()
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
    for (const k in mutate) if (!(k in original)) delete f.claims[k]
  }
  Object.assign(f.claims, original, { sub: 'another-owner' })
  assert.equal((await f.rpc('tools/list')).status, 403)
  Object.assign(f.claims, original, { scope: 'mailbox:read' })
  assert.equal((await f.call('reply', { request_id: id, text: 'no' })).isError, true)
  assert.equal((await f.rpc('tools/list')).status, 200)
  assert.equal((await f.call('read_request', { request_id: id, service: 'other' })).isError, true)
  assert.equal(f.wire.length, 0)
})

function signedAccess(issuer, typ = 'at+jwt') {
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString('base64url')
  const { privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' })
  const input = encode({ alg: 'ES256', typ }) + '.' + encode({ iss: issuer })
  const signature = sign('sha256', Buffer.from(input), { key: privateKey, dsaEncoding: 'ieee-p1363' })
  return input + '.' + signature.toString('base64url')
}

async function introspectedStatus(f, bearer, changes = {}) {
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
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.issuer), { token_use: 'refresh_token' }), 401)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.issuer).split('.').slice(0, 2).join('.')), 401)
})

test('issuer fallback refuses different and conflicting issuers', async (t) => {
  const f = await fixture(t)
  const bearer = signedAccess(f.cfg.issuer)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.resource)), 401)
  assert.equal(await introspectedStatus(f, bearer, { iss: f.cfg.resource }), 401)
  assert.equal(await introspectedStatus(f, bearer, { iss: null }), 401)
  assert.equal(await introspectedStatus(f, signedAccess(f.cfg.resource), { iss: f.cfg.issuer }), 401)
  f.cfg.introspection = f.cfg.resource
  assert.equal(await introspectedStatus(f, bearer), 401)
})

test('private endpoints, prospectively public metadata, methods, hosts, origins and callback restrictions', async (t) => {
  const f = await fixture(t)
  const base = 'http://' + f.cfg.mcp.host
  const meta = await (await fetch(base + '/.well-known/oauth-protected-resource/mcp')).json()
  assert.deepEqual(meta.authorization_servers, [f.cfg.issuer])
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
    assert.ok(lines.length === 1 && lines[0] === 'mailbox callback origin refused\n')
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
  for (const text of [q, f.secret, 'https://events.example.invalid/callback'])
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

test('real TLS request format for fake IdP and receiver: selected IP and peer name pinned, redirects refused, no ambient credentials', async (t) => {
  const f = await fixture(t),
    dir = await mkdtemp(join(tmpdir(), 'adk-fake-tls-'))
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
    r.end(JSON.stringify(f.claims))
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

test('a final fences a pending wake retry and pending progress across process restart', async (t) => {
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
  assert.equal(f.events.length, 1)
  assert.deepEqual(
    f.wire.map((m) => m.kind),
    ['progress', 'final'],
  )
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
  assert.throws(() => config({ ...f.env, ADK_MAILBOX_SERVICE: 'grokbot' }))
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

test('each service wakes once through its own path and answers only its own request across restart', { timeout: 60000 }, async (t) => {
  const extra = await extraServices(),
    f = await fixture(t, { extraEnv: extra.env }),
    dot = randomUUID(),
    grok = randomUUID(),
    pickle = randomUUID()
  f.claims.client_id = 'dot-client'
  await f.subscribe()
  f.setRoutine(0)
  assert.equal((await f.register(dot, 'dot question')).status, 202)
  assert.equal((await f.register(grok, 'grok question', 'grokbot')).status, 202)
  assert.equal((await f.register(pickle, 'pickle question', 'pickle')).status, 202)
  await f.flush()
  await until(() => extra.count('wait'), 'the sent Pickle request must be awaited')
  delete f.claims.client_id
  assert.equal((await f.rpc('tools/list')).status, 403)
  f.claims.client_id = 'dot-client'
  const waits = await extra.count('wait')
  await f.restart()
  f.advance(10_000)
  await f.flush()
  await until(async () => (await extra.count('wait')) > waits, 'waiting must resume after restart')
  assert.deepEqual(f.routines, [
    {
      url: extra.env.ADK_MAILBOX_GROK_URL,
      body: JSON.stringify({ request_id: grok }),
      headers: { 'content-type': 'application/json', authorization: 'Bearer ' + extra.key },
    },
  ])
  assert.equal(await extra.count('send'), 1)
  assert.equal(f.wire.filter((m) => m.request_id === grok && m.kind === 'progress').length, 1)
  assert.deepEqual(f.events.map((e) => e.data.data), [{ request_id: dot }])

  for (const [id, bearer] of [
    [dot, f.grokToken],
    [pickle, f.grokToken],
    [grok, f.token],
    [pickle, f.token],
  ]) {
    assert.equal((await f.call('read_request', { request_id: id }, bearer)).content[0].text, 'not open')
    assert.match((await f.call('reply', { request_id: id, text: 'stolen' }, bearer)).content[0].text, /404/)
  }
  const subscription = {
    name: 'mailbox.requested',
    arguments: {},
    delivery: { mode: 'webhook', url: 'https://events.example.invalid/callback', secret: f.secret },
  }
  for (const method of ['events/list', 'events/subscribe', 'events/unsubscribe'])
    assert.ok((await (await f.rpc(method, subscription, f.grokToken)).json()).error)
  assert.match((await f.call('read_request', { request_id: grok }, f.grokToken)).content[0].text, /grok question/)
  assert.equal((await f.call('reply', { request_id: grok, text: 'grok answer' }, f.grokToken)).isError, false)
  assert.equal((await f.call('reply', { request_id: dot, text: 'dot answer' })).isError, false)

  const advanceUntil = (check, message) =>
    until(async () => {
      f.advance(1000)
      await f.flush()
      return check()
    }, message)
  await extra.answer('completed', 'late answer to an earlier conversation')
  await until(extra.taken, 'the unmarked reply must be consumed')
  const consumed = await extra.count('wait')
  await advanceUntil(async () => (await extra.count('wait')) > consumed, 'waiting must continue')
  assert.equal(f.committed.has(pickle), false)
  const mark = '[ADK-' + pickle.slice(0, 8) + ']',
    long = '🙂'.repeat(1000) + 'end'
  await extra.answer('completed', 'unrelated chat', mark + '\n' + long)
  await advanceUntil(() => f.committed.has(pickle), 'the marked reply must become final')
  const answered = f.delivered.filter((m) => m.request_id === pickle)
  assert.deepEqual(answered.map((m) => m.kind), ['progress', 'final'])
  assert.ok(answered.every((m) => m.text.length <= 1600 && m.text.isWellFormed()))
  assert.equal(answered.map((m) => m.text.replace(/^\(\d\/\d\)\n/, '')).join(''), long)
  assert.equal(await extra.count('send'), 1)
  assert.deepEqual([...f.committed.keys()].sort(), [dot, grok, pickle].sort())

  f.setRoutine(401)
  assert.equal((await f.register(randomUUID(), 'refused', 'grokbot')).status, 202)
  await f.flush()
  assert.equal((await f.register(randomUUID(), 'disabled', 'grokbot')).status, 403)
  assert.equal(f.routines.length, 2)
  const stored = await readFile(join(f.dir, 'mailbox.sqlite'))
  for (const secret of [extra.key, extra.env.ADK_MAILBOX_GROK_URL, f.grokToken, f.token])
    assert.equal(stored.includes(secret), false)
  for (const { argv, env } of await extra.calls()) {
    assert.equal(JSON.stringify([argv, env]).includes(extra.key), false)
    assert.deepEqual(Object.keys(env).filter((name) => name.startsWith('ADK_')), [])
  }
  await f.restart({ grok: { ...f.cfg.grok, key: 'rotated-' + randomUUID() } })
  assert.equal((await f.register(randomUUID(), 'rotated', 'grokbot')).status, 202)
  for (const name of Object.keys(extra.env)) assert.throws(() => config({ ...f.env, [name]: undefined }))
})

test('a killed process never repeats an uncertain routine POST or Pickle send', { timeout: 30000 }, async (t) => {
  const extra = await extraServices(),
    f = await fixture(t, { extraEnv: extra.env }),
    grok = randomUUID(),
    pickle = randomUUID()
  await writeFile(join(extra.home, 'hang'), '')
  const env = {
    ...f.env,
    ...await mailboxAddresses(),
    ADK_MAILBOX_STATE: await mkdtemp(join(tmpdir(), 'adk-crash-')),
  }
  const source = `
    import {config} from './dist/config.js'
    import {launch} from './dist/server.js'
    await launch(config(process.env),{now:()=>Number(process.env.TEST_NOW),introspect:async()=>({active:false}),
      secrets:{get:async()=>null,set:async()=>{},remove:async()=>{}},callback:async()=>({status:500,body:''}),
      routine:()=>{process.send('routine');return new Promise(()=>{})}})
    process.send('ready')
  `
  let child,
    routines = 0
  const start = async (now) => {
    child = spawn(process.execPath, ['--input-type=module', '-e', source], {
      env: { ...env, TEST_NOW: String(now) },
      stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
    })
    let ready = false
    child.on('message', (m) => {
      if (m === 'routine') routines++
      else ready = true
    })
    await until(() => ready, 'driver must start')
  }
  const kill = async () => {
    const exit = once(child, 'exit')
    child.kill('SIGKILL')
    await exit
  }
  const strays = new Set()
  t.after(async () => {
    if (child && child.exitCode === null && child.signalCode === null) await kill()
    for (const pid of strays) process.kill(pid, 'SIGKILL')
  })
  const now = Date.now()
  await start(now)
  for (const [id, service] of [
    [grok, 'grokbot'],
    [pickle, 'pickle'],
  ])
    assert.equal(
      (await f.post(env.ADK_MAILBOX_REGISTER, '/requests', { request_id: id, service, text: 'once' })).status,
      202,
    )
  await until(async () => routines && (await extra.count('send')), 'both wakes must be in flight')
  for (const { pid } of await extra.calls()) strays.add(pid)
  await kill()
  await start(now + 60_000)
  await until(() => new Set(f.wire.map((m) => m.request_id)).size === 2, 'both uncertain wakes must be reported')
  assert.equal(routines, 1)
  assert.deepEqual((await extra.calls()).map(({ argv }) => argv[0]), ['send'])
  assert.deepEqual(f.wire.map((m) => [m.kind, m.request_id]).sort(), [
    ['progress', grok],
    ['progress', pickle],
  ].sort())
})

test('a refused routine key stays disabled across URL changes and transient failures never replay', async (t) => {
  const { env } = await extraServices(),
    f = await fixture(t, { extraEnv: env }),
    ids = []
  for (const status of [200, 429, 503, 403]) {
    const id = randomUUID()
    ids.push(id)
    f.setRoutine(status)
    assert.equal((await f.register(id, 'private', 'grokbot')).status, 202)
    await f.flush()
    f.advance(10_000)
    await f.flush()
  }
  assert.deepEqual(f.routines.map(({ body }) => JSON.parse(body).request_id), ids)
  assert.deepEqual(f.wire.map(({ request_id, kind }) => [request_id, kind]), ids.slice(1).map((id) => [id, 'progress']))
  await f.restart({ grok: { ...f.cfg.grok, url: 'https://routine.example.invalid/another' } })
  assert.equal((await f.register(randomUUID(), 'disabled', 'grokbot')).status, 403)
})

test('Pickle resumes a split answer after a 503 and restart without another CLI reply', { timeout: 10000 }, async (t) => {
  const extra = await extraServices(),
    f = await fixture(t, { extraEnv: { ...extra.env, HOME: extra.home, PATH: '/usr/bin:/bin' } }),
    id = randomUUID(),
    mark = '[ADK-' + id.slice(0, 8) + ']',
    text = 'a'.repeat(1579) + '🙂'.repeat(1000)
  assert.equal((await f.register(id, 'first', 'pickle')).status, 202)
  await until(() => extra.count('wait'), 'Pickle must wait for the first answer')
  const calls = await extra.calls()
  assert.ok(calls[0].argv[1].startsWith(mark))
  assert.deepEqual(calls[0].argv.slice(-2), ['--to', 'pickle'])
  for (const { env } of calls) {
    assert.equal(env.OHEASY_HOME, extra.home)
    assert.deepEqual(Object.keys(env).sort(), ['HOME', 'OHEASY_HOME', 'OHEASY_NO_DOWNLOAD', 'OHEASY_WAIT_CAP', 'PATH'])
  }
  f.setReply(503)
  await extra.answer('completed', mark + '\n' + text)
  await until(() => f.wire.length, 'first part must reach AgentDesk')
  await f.flush()
  assert.deepEqual(f.wire.map((m) => m.kind), ['progress'])
  await f.restart()
  f.setReply(204)
  f.advance(5000)
  await f.flush()
  await until(() => f.committed.has(id), 'all remaining parts must survive restart')
  assert.deepEqual(f.delivered.map((m) => m.kind), ['progress', 'progress', 'final'])
  assert.deepEqual(f.wire[0], f.delivered[0])
  assert.ok(f.delivered.every((m) => m.text.isWellFormed() && m.text.length <= 1600))
  assert.equal(f.delivered.map((m) => m.text.replace(/^\(\d\/\d\)\n/, '')).join(''), text)
  assert.deepEqual((await extra.calls()).map(({ argv }) => argv[0]), ['send', 'wait'])
})

test('Pickle waits for app input once, queues the next request and stops a blocked send on shutdown', { timeout: 10000 }, async (t) => {
  const extra = await extraServices(),
    f = await fixture(t, { extraEnv: extra.env }),
    first = randomUUID(),
    next = randomUUID()
  assert.equal((await f.register(first, 'first', 'pickle')).status, 202)
  await until(() => extra.count('wait'), 'first wait must start')
  assert.equal((await f.register(next, 'next', 'pickle')).status, 202)
  for (let i = 1; i <= 2; i++) {
    await extra.answer('input_required')
    await until(async () => {
      f.advance(1000)
      await f.flush()
      return (await extra.count('wait')) > i
    }, 'waiting must continue without answering the approval card')
  }
  assert.deepEqual(f.wire, [{ request_id: first, kind: 'progress', text: '피클 앱에서 확인이 필요합니다.' }])
  assert.deepEqual((await extra.calls()).map(({ argv }) => argv[0]), ['send', 'wait', 'wait', 'wait'])
  await writeFile(join(extra.home, 'hang'), '')
  f.setReply(400)
  await extra.answer('completed', '[ADK-' + first.slice(0, 8) + '] ' + 'x'.repeat(3200))
  await until(async () => (await extra.count('send')) === 2 && f.wire.length >= 2, 'next send must start')
  await f.flush()
  f.setReply(204)
  await f.restart()
  await until(() => f.delivered.some((m) => m.request_id === next), 'interrupted send must report uncertainty')
  assert.deepEqual(f.wire.map((m) => [m.request_id, m.kind]), [
    [first, 'progress'],
    [first, 'progress'],
    [next, 'progress'],
  ])
  assert.equal(await extra.count('send'), 2)
})

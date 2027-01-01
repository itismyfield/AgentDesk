import assert from 'node:assert/strict'
import { fork, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempDisposableSync, readFileSync, readdirSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { roomChat } from '../src/chat.ts'
import { recording } from '../src/record.ts'
import { openVoiceDb } from '../src/budget.ts'
import { goodbye, listening, phraseList, unanswered } from '../src/fillers.ts'
import { clipSettings, speechVoice, ttsFrameBytes } from '../src/model_config.ts'
import { prepareVoicePhrases, startAssistant } from '../src/main.ts'
import { lab, settings } from './assistant.ts'

test('voice_startup_isolated and voice_external_opt_out', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const f = lab(dir.path)
  const start = (options: object) => startAssistant({ ...settings, ...options }, f.gateway, f.http, f.models, f.speech)
  assert.equal(await start({ VOICE_EXTERNAL: '0' }), undefined)
  await assert.rejects(start({ VOICE_HOST: '' }))
  await assert.rejects(start({ VOICE_MODELS: '{"model":"unpriced"}' }))
  await assert.rejects(start({ VOICE_EXPERIMENT_APPROVED: '' }))
  await assert.rejects(start({ VOICE_API_TOKEN: '' }))
  for (const VOICE_LATE_MS of ['-1', '1.5', '']) await assert.rejects(start({ VOICE_LATE_MS }))
  await assert.rejects(prepareVoicePhrases({ ...settings, VOICE_EXTERNAL: '0' }, dir.path, f.speech))
  await assert.rejects(prepareVoicePhrases({ ...settings, VOICE_EXPERIMENT_APPROVED: '' }, dir.path, f.speech))
  assert.deepEqual(f.calls, [])
  assert.deepEqual(readdirSync(dir.path), [])

  {
    using db = openVoiceDb(dir.path)
    const clips = db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
    for (const text of phraseList) clips.run(text, clipSettings, Buffer.alloc(ttsFrameBytes))
  }
  const phrases = await prepareVoicePhrases({ ...settings, DISCORD_BOT_TOKEN: '', VOICE_API_TOKEN: '' }, dir.path, f.speech,
    () => ({ async run() { return { text: '', confidence: null } }, close() {} }))
  assert.deepEqual(phrases, { made: 0, skipped: phraseList.length, mismatched: 0, remaining: 0 })
  assert.deepEqual(f.calls, [])
})

test('voice_waits_for_the_owner_after_model_startup', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const start = Date.now()
  t.mock.method(performance, 'now', () => Date.now() - start)
  const ready: number[] = []
  t.mock.method(console, 'error', (line: string) => { if (line === '준비됨') ready.push(Date.now()) })
  for (const arrival of ['later', 'during startup', 'never']) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path), at = Date.now()
    let unloaded = false
    const opening = startAssistant({ ...settings, VOICE_CALL_MINUTES: '0.1' }, f.gateway, f.http, () => ({
      ...f.models(),
      transcribe: () => new Promise(resolve => setTimeout(resolve, 25_000, { text: '', confidence: 1 })),
      close() { unloaded = true },
    }), f.speech)
    await setImmediate()
    t.mock.timers.tick(24_999)
    assert.deepEqual([ready, f.calls.includes('join')], [[], false])
    t.mock.timers.tick(1)
    const voice = await opening
    assert.deepEqual(ready.splice(0), [at + 25_000])
    await f.join(arrival === 'during startup')
    if (arrival !== 'during startup') {
      t.mock.timers.tick(arrival === 'never' ? 899_999 : 60_000)
      await setImmediate()
      assert.deepEqual([f.closed(), unloaded, f.calls.includes('join'), f.chat.size], [false, false, false, 0])
      if (arrival === 'never') {
        t.mock.timers.tick(1)
        const report = await voice!.finished
        assert.deepEqual([unloaded, f.closed(), report.failures, report.limitReached, f.notices, report.usage], [true, true, 0, false, [], []])
        continue
      }
      await f.arrive()
    }
    assert.equal(f.calls.filter(c => c === 'join').length, 1)
    t.mock.timers.tick(5999)
    await setImmediate()
    assert.equal(f.closed(), false)
    t.mock.timers.tick(1)
    assert.equal((await voice!.finished).limitReached, true)
    assert.ok(unloaded)
  }
})

test('voice_call_report_lists_the_pause_of_an_interrupted_sentence', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  {
    using db = openVoiceDb(dir.path)
    for (const text of phraseList)
      db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(text, clipSettings, Buffer.alloc(500 * ttsFrameBytes, 7))
  }
  const f = lab(dir.path)
  let sent = 0
  const joinVoice = f.gateway.join
  f.gateway.join = (...args) => ({ ...joinVoice(...args), send() { sent++; return true } })
  const voice = await startAssistant(settings, f.gateway, f.http, f.models, f.speech)
  await f.join()
  await setImmediate()
  f.speak()
  const run = async (ms: number, until = () => false) => {
    for (let at = 0; at < ms && !until(); at += 20) { t.mock.timers.tick(20); await setImmediate() }
  }
  await run(20_000, () => sent === 10)
  assert.equal(sent, 10)
  f.speak()
  for (let i = 0; i < 5; i++) await setImmediate()
  await run(3000)
  f.depart()
  const report = await voice!.finished
  assert.deepEqual(report.pauses.slice(0, 1).map(({ start_ms, ...row }) => ({ ...row })),
    [{ stop_ms: 0, reason: 'speech', paused_ms: 200, resumed_ms: null }])
})

test('voice_call_report_marks_each_sent_synthesis_and_its_resumption', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const pcm16 = Buffer.alloc(ttsFrameBytes, 7), more = Promise.withResolvers<void>()
  {
    using db = openVoiceDb(dir.path)
    db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(unanswered, clipSettings, pcm16)
  }
  const f = lab(dir.path), joinVoice = f.gateway.join, sent: number[] = []
  let text = '길게 설명해 줘', rejected = false, rejectSend = false
  f.gateway.join = (...args) => ({ ...joinVoice(...args), send(packet) {
    if (rejectSend) { rejected = true; return false }
    if (!packet.equals(Buffer.from([0xf8, 0xff, 0xfe]))) sent.push(Date.now())
    return true
  } })
  const voice = await startAssistant(settings, f.gateway, async (url, init) => {
    if (url.endsWith('/api/decision')) return Response.json({ answer: text === '응' ? 'backchannel' : 'chat', confidence: 1 })
    if (!url.includes('/v1beta/interactions')) return f.http(url, init)
    if (text === '다시 말해 줘') return new Response(null, { status: 429 })
    const reply = text === '길게 설명해 줘' ? '첫째야. 둘째야. 셋째야.' : '짧은 답이야.'
    return new Response([
      { event_type: 'step.start', index: 0, step: { type: 'model_output' } },
      { event_type: 'step.delta', index: 0, delta: { type: 'text', text: reply } },
      { event_type: 'interaction.completed', interaction: { status: 'completed' } },
    ].map(event => 'data: ' + JSON.stringify(event) + '\n\n').join(''), { headers: { 'content-type': 'text/event-stream' } })
  }, () => ({ ...f.models(), async transcribe() { return { text, confidence: 1 } } }), () => async function* (line) {
    yield { type: 'audio', pcm16 }
    if (line.trim() === '첫째야.') await more.promise
    yield { type: 'audio', pcm16 }
  })
  const speak = async (words: string) => { text = words; f.speak(); await setImmediate(); f.endSpeech(); await setImmediate() }
  const run = async (ms: number, until = () => false) => {
    for (let at = 0; at < ms && !until(); at += 20) { t.mock.timers.tick(20); await setImmediate() }
  }
  await f.join()
  await setImmediate()
  await speak(text)
  await run(3000, () => sent.length === 1)
  assert.equal(sent.length, 1)
  await speak('응')
  more.resolve()
  await run(3000)
  assert.equal(sent.length, 4)
  f.reconnect()
  await setImmediate()
  await speak('짧게 말해 줘')
  await run(3000)
  await speak('다시 말해 줘')
  await run(3000)
  rejectSend = true
  await speak('한 번 더 부탁해')
  await run(3000)
  f.depart()
  const report = await voice!.finished
  assert.deepEqual([sent.length, rejected], [7, true])
  assert.deepEqual(report.clips, [
    { at_ms: sent[0], kind: 'first', resumed: false }, { at_ms: sent[1], kind: 'first', resumed: true },
    { at_ms: sent[2], kind: 'rest', resumed: false }, { at_ms: sent[4], kind: 'whole', resumed: false },
    { at_ms: sent[6], kind: 'phrase', resumed: false },
  ])
})

test('voice_call_report_lists_the_connection', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const head = spawnSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).stdout.trim()
  const dave = (protocolVersion: number) => ({ protocolVersion, encrypts: true })
  const run = async (ms: number) => { for (let at = 0; at < ms; at += 20) { t.mock.timers.tick(20); await setImmediate() } }
  for (const { states, steps, joins, reconnects, git = true } of [
    { states: [null, dave(1)], steps: ['speak', 'speak'], joins: [null], reconnects: 0 },
    { states: [dave(1), dave(2)], steps: ['speak', 'reconnect', 'speak'], joins: [dave(1), dave(2)], reconnects: 1 },
    { states: [], steps: ['speak'], joins: [null], reconnects: 0 },
    { states: [], steps: [], joins: [null], reconnects: 0, git: false },
  ]) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    {
      using db = openVoiceDb(dir.path)
      for (const text of phraseList)
        db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(text, clipSettings, Buffer.alloc(3 * ttsFrameBytes, 7))
    }
    const f = lab(dir.path), pending = [...states]
    let sent = 0
    const joinVoice = f.gateway.join
    f.gateway.join = (...args) => ({
      ...joinVoice(...args), send() { sent++; return true },
      dave() {
        if (!states.length) throw new Error('unreadable')
        return pending.length > 1 ? pending.shift()! : pending[0]
      },
    })
    const path = process.env.PATH
    if (!git) process.env.PATH = dir.path
    let voice: Awaited<ReturnType<typeof startAssistant>>
    try { voice = await startAssistant(settings, f.gateway, f.http, f.models, f.speech) } finally { process.env.PATH = path }
    await f.join()
    await setImmediate()
    for (const step of steps) {
      if (step === 'reconnect') { f.reconnect(); continue }
      const before = sent
      f.speak()
      await run(200)
      f.endSpeech()
      await run(12_000)
      assert.ok(sent > before)
    }
    f.depart()
    const { connection } = await voice!.finished
    assert.equal(connection.revision, git ? head : null)
    assert.equal(typeof connection.dirty, git ? 'boolean' : 'object')
    assert.deepEqual(connection.joins, joins.map((dave, i) => ({ generation: i + 1, dave })))
    assert.equal(connection.reconnects, reconnects)
  }
})

test('voice_limits_end_the_call', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const start = Date.now()
  t.mock.method(performance, 'now', () => Date.now() - start)
  for (const options of [{ VOICE_MONTHLY_MICROS: '1' }, { VOICE_CALL_MINUTES: '0.01' }]) for (const [frames, departure] of [[0, false], [1, false], [300, false], [300, true]] as const) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    if (frames) {
      using db = openVoiceDb(dir.path)
      db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(goodbye, clipSettings, Buffer.alloc(frames * ttsFrameBytes, 7))
    }
    const f = lab(dir.path)
    const countRequests = () => f.calls.filter(c => c === 'speech').length
    let sent = 0, requestsAtPlayback = 0
    const joinVoice = f.gateway.join
    f.gateway.join = (...args) => {
      const link = joinVoice(...args)
      return { ...link, send(packet: Buffer) {
        if (!sent) requestsAtPlayback = countRequests()
        assert.equal(f.closed(), false)
        sent++
        if (departure && sent === 1) f.depart()
        return link.send(packet)
      } }
    }
    const voice = await startAssistant({ ...settings, ...options }, f.gateway, f.http, f.models, f.speech)
    await f.join()
    await setImmediate()
    if (options.VOICE_MONTHLY_MICROS) f.speak()
    for (let elapsed = 0; !f.closed() && elapsed < 5640; elapsed += 20) {
      t.mock.timers.tick(20)
      await setImmediate()
    }
    assert.equal(f.closed(), true)
    const report = await voice!.finished
    if (departure) assert.equal(sent, 1)
    else if (frames <= 1) assert.equal(sent, frames ? 6 : 0)
    else assert.ok(sent > 0 && sent <= 250)
    if (frames) assert.equal(countRequests(), requestsAtPlayback)
    assert.equal(f.notices.filter(text => /한도/.test(text)).length, 1)
    assert.equal(f.notices.at(-1), goodbye)
    assert.equal([...f.chat.values()].some(s => s.includes(goodbye)), frames === 1)
    assert.equal(f.calls.at(-1), '/api/discord/send')
    assert.equal(report.usage.find(row => row.model === speechVoice)?.limited ?? 0, countRequests())
  }
  for (const status of [503, 403, undefined]) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path)
    let interrupted = false
    const voice = await startAssistant({ ...settings, VOICE_CALL_MINUTES: '0.2' }, f.gateway,
      (url, init) => interrupted && url.endsWith('/api/users')
        ? status === undefined ? new Promise<Response>(() => {}) : Promise.resolve(new Response(null, { status }))
        : f.http(url, init), f.models, f.speech)
    await f.join()
    await setImmediate()
    interrupted = true
    t.mock.timers.tick(10_000)
    await setImmediate()
    t.mock.timers.tick(2000)
    await setImmediate()
    const report = await voice!.finished
    assert.equal(report.limitReached, status !== 403)
    assert.ok(f.closed())
    assert.equal(f.notices.filter(text => text === goodbye).length, 0)
  }
})

test('voice_owner_departure and voice_audio_never_persisted', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const worker = spawnSync('python3', ['-B', '-m', 'unittest', 'discover', '-s', 'tests', '-p', 'test_endpoint.py', '-k', 'voice_audio_never_persisted'], {
    cwd: new URL('../', import.meta.url),
    env: { PATH: process.env.PATH, HOME: dir.path, TMPDIR: dir.path }, timeout: 20_000,
  })
  assert.equal(worker.status, 0)
  assert.deepEqual(readdirSync(dir.path), [])
  const f = lab(dir.path)
  const voice = await startAssistant(settings, f.gateway, f.http, f.models, f.speech)
  await f.join()
  await assert.rejects(startAssistant(settings, f.gateway, f.http, f.models, f.speech))
  f.speak()
  await setImmediate()
  f.depart()
  await voice!.finished
  assert.ok(f.closed())
  assert.deepEqual(readdirSync(dir.path), ['voice.sqlite'])
  assert.equal(f.calls.filter(c => c === 'gateway').length, 1)
  assert.deepEqual(f.notices.filter(text => !text.includes('글로 기록하고')), [])
})

test('voice_kill_keeps_text and voice_gateway_failure_isolated', { timeout: 10000 }, async t => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const accepted = Promise.withResolvers<string>(), complete = Promise.withResolvers<void>()
  const answers: string[] = []
  const text = createServer(async (req, res) => {
    if (req.url === '/api/agents/auto/handoff') {
      let data = ''
      for await (const chunk of req) data += chunk
      accepted.resolve(JSON.parse(data).prompt)
      await complete.promise
      answers.push('조사 완료')
    }
    res.end(JSON.stringify(answers))
  })
  text.listen(0, '127.0.0.1')
  await once(text, 'listening')
  const origin = 'http://127.0.0.1:' + (text.address() as { port: number }).port
  const f = lab(dir.path)
  const broken = await startAssistant(settings, f.gateway, f.http, f.models, f.speech)
  await f.join()
  f.disconnect()
  assert.ok((await broken!.finished).failures > 0)
  assert.deepEqual(await (await fetch(origin)).json(), [])
  const child = fork(new URL('./assistant.ts', import.meta.url), [dir.path, origin], {
    env: { HOME: dir.path, TMPDIR: dir.path }, execArgv: [],
  })
  t.after(() => { child.kill(); text.close() })
  const exit = once(child, 'exit')
  const [[frame], request] = await Promise.all([once(child, 'message'), accepted.promise])
  assert.match(request, /보고서 찾아줘/)
  child.kill('SIGKILL')
  assert.equal((await exit)[1], 'SIGKILL')
  complete.resolve()
  await setImmediate()
  assert.deepEqual(await (await fetch(origin)).json(), ['조사 완료'])
  for (const name of readdirSync(dir.path)) {
    assert.match(name, /^voice\.sqlite(-journal)?$/)
    const bytes = readFileSync(join(dir.path, name))
    const pcm = Buffer.from(frame.pcm, 'hex')
    assert.ok(!bytes.includes(pcm) && !bytes.includes(pcm.toString('base64')))
  }
  using db = openVoiceDb(dir.path, true)
  assert.equal(db.prepare('SELECT transcript FROM recent_voice_log').get()?.transcript, '보고서 찾아줘')
  assert.ok(Number(db.prepare("SELECT sum(micros) AS cost FROM voice_usage WHERE model='gemini-decision-2'").get()?.cost) > 0)
})

test('voice_room_edits_one_post_through_bursts_and_reconnect', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const f = lab(dir.path)
  const warning = t.mock.method(console, 'error', () => {})
  let text = '', limited = true, outage = false
  const answered: string[] = [], contexts: string[] = []
  const voice = await startAssistant(settings, f.gateway, async (url, init) => {
    if (url.includes('/v1beta/interactions') && JSON.parse(String(init.body)).response_format.type === 'text') {
      const { request, conversation } = JSON.parse(JSON.parse(String(init.body)).input)
      answered.push(request)
      contexts.push(JSON.stringify(conversation))
      const frame = (data: unknown) => 'data: ' + JSON.stringify(data) + '\n\n'
      return new Response(frame({ event_type: 'step.start', index: 0, step: { type: 'model_output' } })
        + frame({ event_type: 'step.delta', index: 0, delta: { type: 'text', text: '응답' } })
        + frame({ event_type: 'interaction.completed', interaction: { status: 'completed' } }), { headers: { 'content-type': 'text/event-stream' } })
    }
    if (outage && url.endsWith('/api/users')) return new Response(null, { status: 503 })
    if (url.endsWith('/api/decision')) return Response.json({ answer: 'chat', confidence: 1 })
    if (init.method === 'PATCH' && limited) {
      limited = false
      return Response.json({ retry_after: 0.2 }, { status: 429 })
    }
    return f.http(url, init)
  }, () => ({ ...f.models(), async transcribe() { return { text, confidence: 1 } } }), f.speech)
  assert.match(warning.mock.calls[0].arguments[0], /문구 34개/)
  await f.join()
  await setImmediate()
  assert.equal(f.chat.size, 1)
  assert.equal(f.guest(), false)
  t.mock.timers.tick(160)
  await setImmediate()
  t.mock.timers.tick(200)
  await setImmediate()
  outage = true
  t.mock.timers.tick(10000)
  await setImmediate()
  for (const line of ['하늘색', '첫 대화', '나'.repeat(1994) + '😀' + '나'.repeat(210), '마지막 대화']) {
    if (line === '첫 대화') f.reconnect()
    text = line
    f.speak()
    await setImmediate()
    t.mock.timers.tick(1000)
    await setImmediate()
    t.mock.timers.tick(400)
    await setImmediate()
  }
  f.depart()
  await voice!.finished
  assert.ok(f.chat.size > 1)
  assert.ok([...f.chat.values()].every(s => s.length <= 2000 && !s.includes('[origin=')))
  assert.match([...f.chat.values()].join(''), /하늘색.*첫 대화.*나{1900}.*마지막 대화/s)
  assert.deepEqual(answered.slice(0, 2), ['하늘색', '첫 대화'])
  assert.ok(contexts[1].includes('하늘색'))
  assert.ok([...f.chat.values()].join('').includes('나'.repeat(1994) + '😀' + '나'.repeat(210)))
  const expires = Date.now() + 30 * 86_400_000
  const clean = async (ms: number, reject = false) => {
    t.mock.timers.setTime(ms)
    const next = lab(dir.path)
    const session = await startAssistant(settings, next.gateway, async (url, init) =>
      reject && init.method === 'DELETE' ? new Response(null, { status: 503 }) : f.http(url, init), next.models)
    await session!.stop()
  }
  const count = f.chat.size
  await clean(expires - 60000)
  assert.equal(f.chat.size, count)
  await clean(expires, true)
  assert.equal(f.chat.size, count)
  f.chat.delete(f.chat.keys().next().value!)
  await clean(expires + 1000)
  assert.equal(f.chat.size, 0)
  using db = openVoiceDb(dir.path)
  assert.equal(db.prepare('SELECT count(*) AS pending FROM voice_posts').get()!.pending, 0)
})

test('voice_room_requires_consent_and_publish_authority_before_listening', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const f = lab(dir.path)
  await assert.rejects(startAssistant(settings, f.gateway, async (url, init) =>
    url.endsWith('/bindings') ? Response.json({ bindings: [{ channelId: settings.VOICE_TEXT_CHANNEL_ID,
      agentId: settings.VOICE_AGENT_ID, discord_channel_alt: settings.VOICE_CHANNEL_ID }] }) : f.http(url, init), f.models, f.speech))
  assert.ok(!f.calls.includes('gateway'))
  const voice = await startAssistant(settings, f.gateway, async (url, init) =>
    url.includes('/api/v10/') ? new Response(null, { status: 403 }) : f.http(url, init), f.models, f.speech)
  await f.join()
  await setImmediate()
  const closed = f.closed()
  await voice!.stop()
  assert.equal(closed, true)
})

test('voice_playback_exports_one_offline_listening_sample', () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const output = join(dir.path, 'listen.wav')
  {
    using db = openVoiceDb(join(dir.path, '.local/state/agentdesk-voice'))
    for (const [i, text] of phraseList.entries())
      db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(text, clipSettings, Buffer.alloc(960, 1 + i))
  }
  const r = spawnSync(process.execPath, ['bench/playback.ts', '--mix', output], { env: { HOME: dir.path } })
  assert.equal(r.status, 0)
  assert.ok(readdirSync(dir.path).includes('listen.wav'))
  const wav = readFileSync(output)
  assert.equal(wav.readUInt32LE(40), wav.length - 44)
  assert.equal(wav.readUInt32LE(24), 24000)
  let offset = 44
  for (const text of listening) {
    assert.deepEqual(wav.subarray(offset, offset + 960), Buffer.alloc(960, 1 + phraseList.indexOf(text)))
    offset += 960 + 12000
  }
  assert.equal(wav.length, offset)
})

test('voice_normal_departure_is_clean_and_rejoin_checks_the_workers', async t => {
  for (const retry of [false, true]) await t.test(retry ? 'unavailable on rejoin' : 'ordinary departure', async () => {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path)
    let unavailable = false
    let rejectReset: ((error: Error) => void) | undefined
    const voice = await startAssistant(settings, f.gateway, f.http, () => ({
      ...f.models(),
      async transcribe() {
        if (unavailable) throw new Error('offline')
        return { text: '', confidence: 1 }
      },
      async detect(pcm) {
        if (!pcm.length && !unavailable) return new Promise<[number, Buffer][]>((_, reject) => { rejectReset = reject })
        return []
      },
      close() { rejectReset?.(new Error('closed')) },
    }), f.speech)
    await f.join()
    await setImmediate()
    if (retry) { unavailable = true; f.reconnect() }
    else f.depart()
    await setImmediate()
    const closed = f.closed()
    await voice!.stop()
    const result = await voice!.finished
    assert.equal(closed, true)
    if (retry) assert.ok(result.failures > 0)
    else assert.equal(result.failures, 0)
  })
})

test('voice_chat_recovers_one_lost_creation_and_the_last_edit', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  using db = openVoiceDb(dir.path)
  const f = lab(dir.path)
  const receipts = new Map<string, Response>()
  let last = false
  const chat = roomChat(db, async (url, init) => {
    const body = JSON.parse(String(init.body))
    if (init.method === 'POST') {
      if (body.enforce_nonce && receipts.has(body.nonce)) return receipts.get(body.nonce)!.clone()
      const response = await f.http(url, init)
      if (body.nonce && body.nonce.length <= 25) receipts.set(body.nonce, response.clone())
      throw new Error('receipt lost')
    }
    if (last) { last = false; return new Response(null, { status: 503 }) }
    return f.http(url, init)
  }, 'test', () => {})
  const writer = chat.open('same-call', settings.VOICE_CHANNEL_ID, 'bot', { id: '1', name: '수달' }, assert.fail)
  const log = recording(db, 'same-call', 1, writer.changed)
  await writer.flush()
  log.heard('가'.repeat(1950), 'reply')
  await setImmediate()
  log.heard('다음 문장', 'reply')
  await setImmediate()
  assert.equal(f.chat.size, 2)
  assert.match([...f.chat.values()].at(-1)!, /다음 문장/)
  last = true
  log.heard('마지막 응답', 'result')
  await writer.finish()
  assert.match([...f.chat.values()].at(-1)!, /다음 문장.*마지막 응답/s)
})

test('voice_chat_retries_the_final_patch_at_shutdown', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  using db = openVoiceDb(dir.path)
  const f = lab(dir.path)
  let failed = false
  const chat = roomChat(db, async (url, init) => {
    if (init.method === 'PATCH' && !f.chat.size) return new Response(null, { status: 404 })
    if (!failed && init.method === 'PATCH') { failed = true; throw new Error('timeout') }
    return f.http(url, init)
  }, 'test', () => {})
  const writer = chat.open('final', settings.VOICE_CHANNEL_ID, 'bot', { id: '1', name: '수달' }, assert.fail)
  await writer.flush()
  const log = recording(db, 'final', 1, writer.changed)
  f.chat.clear()
  log.heard('첫 응답', 'reply')
  await setImmediate()
  assert.equal(f.chat.size, 1)
  log.heard('끝 인사', 'notice')
  await writer.finish()
  assert.match([...f.chat.values()][0], /첫 응답.*끝 인사/s)
})

async function calling(t: TestContext, stateDir: string, api: (path: string, init: RequestInit) => Promise<Response | undefined>) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  t.mock.method(console, 'error', () => {})
  const f = lab(stateDir), cancels: string[] = [], state = { text: '', handoffs: 0, finished: false }
  const voice = await startAssistant(settings, f.gateway, async (url, init) => {
    const { pathname: path } = new URL(url)
    if (path === '/api/decision') return Response.json({ answer: state.text === '멈춰' ? 'stop' : 'research', confidence: 1 })
    const turn = path.endsWith('/handoff') ? ++state.handoffs : 0
    if (path.endsWith('/cancel')) cancels.push(path + ' ' + JSON.parse(String(init.body)).expected_message_id)
    const reply = await api(path, init)
    if (turn) return Response.json({ ok: true, to_agent_id: 'agent', origin_id: JSON.parse(String(init.body)).origin_id, turn_id: `discord:${turn}:${turn}0` })
    return reply ?? f.http(url, init)
  }, () => ({ ...f.models(), transcribe: async () => ({ text: state.text, confidence: 1 }) }), f.speech)
  void voice!.finished.then(() => { state.finished = true })
  await f.join()
  const settle = async () => { for (let i = 0; i < 6; i++) await setImmediate() }
  return { ...f, state, cancels, settle, stop: voice!.stop, async say(text: string) {
    state.text = text
    f.speak()
    await setImmediate()
    t.mock.timers.tick(1000)
    await settle()
  } }
}

test('voice_stop_during_the_last_check_sends_nothing', async t => {
  for (const stops of [false, true]) await t.test(String(stops), async t => {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const gate = Promise.withResolvers<void>()
    let checking = 0, asked = false
    const f = await calling(t, dir.path, async path => {
      if (path === '/api/users' && asked) { checking++; await gate.promise }
      return undefined
    })
    asked = true
    await f.say('보고서 찾아줘')
    assert.equal(checking, 1)
    if (stops) await f.say('멈춰')
    gate.resolve()
    await f.settle()
    assert.equal(f.state.handoffs, stops ? 0 : 1)
    await f.stop()
  })
})
test('voice_leaving_right_after_stop_finishes_the_stop_before_the_call_ends', async t => {
  for (const at of ['handoff', 'cancel', 'cancel without an answer']) await t.test(at, async t => {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const received = Promise.withResolvers<void>(), cancelled = Promise.withResolvers<void>()
    const f = await calling(t, dir.path, async path => {
      if (path.endsWith('/handoff') && at === 'handoff') await received.promise
      if (!path.endsWith('/cancel')) return undefined
      await cancelled.promise
      return Response.json({ ok: true })
    })
    await f.say('보고서 찾아줘')
    await f.say('멈춰')
    f.depart()
    received.resolve()
    await f.settle()
    assert.deepEqual([f.cancels, f.state.finished], [['/api/turns/1/cancel 10'], false])
    if (at === 'cancel without an answer') t.mock.timers.tick(30_000)
    else cancelled.resolve()
    await f.settle()
    assert.equal(f.state.finished, true)
    cancelled.resolve()
    await f.settle()
    await f.stop()
  })
})
test('voice_stop_spares_a_request_made_after_it', async t => {
  for (const leaves of [false, true]) await t.test(leaves ? 'then leaves' : 'in the call', async t => {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const gate = Promise.withResolvers<void>()
    const f = await calling(t, dir.path, async (path, { signal }) => {
      if (!path.endsWith('/watcher-state') || f.state.text !== '멈춰') return undefined
      await Promise.race([gate.promise, once(signal!, 'abort')])
      signal!.throwIfAborted()
      return undefined
    })
    await f.say('보고서 찾아줘')
    await f.say('멈춰')
    await f.say('날씨 찾아줘')
    assert.deepEqual([f.state.handoffs, f.cancels], [2, []])
    if (leaves) f.depart()
    else gate.resolve()
    await f.settle()
    assert.deepEqual(f.cancels, ['/api/turns/1/cancel 10'])
    await f.stop()
  })
})
test('voice_card_post_stops_at_once_when_the_program_stops', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  using db = openVoiceDb(dir.path)
  const stop = new AbortController()
  let requests = 0
  const chat = roomChat(db, (_, init) => new Promise((_, reject) => {
    requests++
    init.signal!.addEventListener('abort', () => reject(new Error('aborted')))
  }), 'test', () => {}, stop.signal)
  const card = chat.card(settings.VOICE_CHANNEL_ID, 'ref', '제목', '글').then(() => 'posted', () => 'stopped')
  await setImmediate()
  stop.abort()
  assert.deepEqual([await Promise.race([card, setImmediate('waiting')]), requests], ['stopped', 1])
})

test('voice_expired_post_delete_limit_does_not_delay_the_next_call', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  using db = openVoiceDb(dir.path)
  const f = lab(dir.path)
  const chat = roomChat(db, async (url, init) => {
    const r = await f.http(url, init)
    if (init.method === 'DELETE') {
      r.headers.set('x-ratelimit-remaining', '0')
      r.headers.set('x-ratelimit-reset-after', '30')
    }
    return r
  }, 'test', () => {})
  await chat.open('old', settings.VOICE_CHANNEL_ID, 'bot', { id: '1', name: '수달' }, assert.fail).flush()
  t.mock.timers.tick(30 * 86_400_000)
  await chat.prune()
  assert.equal(f.chat.size, 0)
  const starting = chat.open('new', settings.VOICE_CHANNEL_ID, 'bot', { id: '1', name: '수달' }, assert.fail).flush()
  await setImmediate()
  const beforeTimeout = f.chat.size
  t.mock.timers.tick(30000)
  await starting
  assert.equal(beforeTimeout, 1)
})

test('voice_result_after_the_call_becomes_one_card_in_the_voice_room', t =>
  resultCards(t, ['left', 'left and restarted', 'stopped', 'disconnected', 'expired', 'post denied']))

test('voice_lost_receipt_before_leave_delivers_one_card_to_the_original_room', async t => {
  for (const ending of ['lost then restarted', 'late then restarted', 'legacy then restarted', 'timeout', 'server error']) await t.test(ending, child => resultCards(child, [ending]))
})

test('voice_unaccepted_handoff_leaves_one_unsent_card_after_departure', async t => {
  for (const ending of ['held', 'unlisted', 'unlisted during departure', 'refused during departure'])
    await t.test(ending, child => resultCards(child, [ending]))
})

async function resultCards(t: import('node:test').TestContext, endings: string[]) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const said = t.mock.method(console, 'error', () => {}), waits = () => said.mock.calls.filter(call => /최대 두 시간/.test(String(call.arguments[0]))).length
  for (const ending of endings) {
    const lost = ending === 'lost then restarted', late = ending === 'late then restarted', legacy = ending === 'legacy then restarted'
    const pending = ending.endsWith(' during departure') ? Promise.withResolvers<Response>() : undefined
    const unsent = ending === 'held' || ending === 'unlisted' || pending !== undefined
    const restart = ending === 'left and restarted' || lost || late || legacy
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const original = `/api/v10/channels/${settings.VOICE_CHANNEL_ID}/messages`
    const oldRoom = lab(dir.path)
    const destinations: string[] = []
    type Card = { id: string; channel_id: string; components: unknown }
    const cards: Card[] = []
    const origins: string[] = [], queried: string[] = [], nonces: string[] = []
    let savedCard: Response | undefined, cardAttempts = 0
    let finished = false
    const run = async (room = settings.VOICE_CHANNEL_ID) => {
      const f = lab(dir.path, room)
      const voice = await startAssistant({ ...settings, VOICE_CHANNEL_ID: room }, f.gateway, async (url, init) => {
        const { pathname, searchParams } = new URL(url), body = init.body ? JSON.parse(String(init.body)) : {}
        if (pathname === '/api/agents') return Response.json({ agents: [{ id: 'helper', name: '오비서', peer_keywords: [] }] })
        if (pathname.endsWith('/handoff')) {
          destinations.push(body.voice_room_id)
          origins.push(body.origin_id)
          if (ending === 'held') return Response.json({ error: 'delegation_worker_cannot_delegate' }, { status: 403 })
          if (ending === 'unlisted') return Response.json({ ok: false, reason: 'unlisted' })
          if (pending) return pending.promise
          if (ending === 'timeout') return new Response(null, { status: 408 })
          if (ending === 'server error') return new Response(null, { status: 503 })
          if (lost && origins.length === 1) throw new Error('lost receipt')
          return Response.json({ ok: true, to_agent_id: 'helper', origin_id: body.origin_id,
            voice_room_id: legacy ? undefined : body.voice_room_id,
            accept_card: ending === 'post denied' ? { error: 'denied' } : { message_id: body.origin_id } })
        }
        if (pathname.endsWith('/input-result')) {
          const origin = searchParams.get('origin_id')!
          queried.push(origin)
          if (!finished || !origins.includes(origin)) return new Response(null, { status: 404 })
          const previous = origin === origins[0], turn_id = previous ? 'discord:1:2' : 'discord:1:3'
          const final_answer_text = previous ? '보고서는 두 개야.' : '오늘 보고서는 세 개야.'
          return Response.json({ ok: true, contract: 'input-result-v1', origin_id: origin, agent_id: 'helper', channel_id: '1', turn_id, consumption: 'consumed',
            terminal: { outcome: 'completed', status: previous && restart ? 'partial' : 'success', final_answer_boundary: { turn_id }, final_answer_text } })
        }
        if (legacy && body.components) {
          nonces.push(body.nonce)
          assert.equal(body.enforce_nonce, true)
          cardAttempts++
          if (savedCard) {
            if (cardAttempts === 2) throw new Error('lost card receipt')
            return savedCard.clone()
          }
        }
        const response = await (pathname === original && body.components ? oldRoom : f).http(url, init)
        if (body.components && response.ok) {
          cards.push(await response.clone().json() as Card)
          if (legacy) { savedCard = response.clone(); throw new Error('lost card receipt') }
        }
        return response
      }, f.models, () => async function* () { yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes) } })
      return { f, voice: voice! }
    }
    const pass = async () => { for (let i = 0; i < 4; i++) { t.mock.timers.tick(10_000); await setImmediate(); await setImmediate() } }
    const request = async (f: ReturnType<typeof lab>) => {
      await f.join()
      f.speak()
      await setImmediate()
      f.endSpeech()
      t.mock.timers.tick(1000)
      await setImmediate()
    }
    const { f, voice } = await run()
    await request(f)
    assert.equal(origins.length, 1)
    assert.deepEqual(destinations, [settings.VOICE_CHANNEL_ID])
    const before = waits()
    if (ending === 'stopped' || ending === 'expired') await voice.stop()
    else if (ending === 'disconnected') f.disconnect()
    else f.depart()
    if (pending) {
      await setImmediate()
      pending.resolve(ending === 'unlisted during departure'
        ? Response.json({ ok: false, reason: 'unlisted' })
        : new Response(null, { status: 422 }))
    }
    const report = await voice.finished
    if (ending === 'post denied') assert.ok(report.failures)
    await setImmediate()
    const lingered = waits() - before
    if (restart) await voice.stop()
    await pass()
    if (unsent) {
      assert.equal(cards.length, 1)
      assert.equal(cards[0].channel_id, settings.VOICE_CHANNEL_ID)
      assert.match(JSON.stringify(cards[0].components), /통화가 끝나서 보내지 않았어/)
      await voice.stop()
      continue
    }
    if (ending === 'expired') t.mock.timers.tick(30 * 86_400_000)
    if (late) t.mock.timers.tick(2 * 86_400_000)
    if (lost) {
      using db = openVoiceDb(dir.path)
      db.prepare("INSERT INTO voice_requests(ref,owner,channel,room,agent,content,state) VALUES(?,?,?,?,?,?,'accepted')")
        .run('other-owner', 'different-owner', settings.VOICE_TEXT_CHANNEL_ID, settings.VOICE_CHANNEL_ID, 'helper', 'unrelated')
    }
    if (ending === 'stopped' || ending === 'disconnected') {
      finished = true
      await pass()
    }
    const next = ending === 'left' ? undefined : await run(restart ? String(BigInt(settings.VOICE_CHANNEL_ID) + 1n) : undefined)
    if (restart) {
      await request(next!.f)
      assert.equal(new Set(origins).size, 2)
    }
    assert.equal(cards.length, 0)
    finished = true
    await pass()
    await pass()
    const expected = legacy ? 1 : 0
    assert.equal(cards.length, expected, ending)
    assert.equal(lingered, expected)
    if (lost) assert.ok(!queried.includes('other-owner'))
    if (legacy) {
      assert.equal(cardAttempts, 3)
      assert.equal(new Set(nonces).size, 1)
      assert.ok(!queried.includes('other-owner'))
      assert.equal(queried.filter(ref => ref === origins[0]).length >= 2, true)
    }
    if (expected) {
      assert.ok(cards[0].channel_id === settings.VOICE_CHANNEL_ID, ending)
      const card = JSON.stringify(cards[0].components)
      assert.match(card, restart ? /오비서한테 맡긴 일이 일부 완료됐어/ : /오비서한테 맡긴 일이 끝났어/)
      assert.match(card, /보고서 검색.*보고서는 두 개야/)
      if (restart) assert.doesNotMatch(card, /끝났어/)
    }
    if (restart) {
      const current = [...next!.f.chat.values()].join('\n')
      assert.match(current, /오늘 보고서는 세 개야/)
      assert.doesNotMatch(current, /보고서는 두 개야/)
    }
    const messages = [...oldRoom.chat.keys()]
    await next?.voice.stop()
    const last = await run(), count = waits()
    await last.f.join()
    await pass()
    last.f.depart()
    await last.voice.finished
    await setImmediate()
    assert.equal(waits(), count)
    assert.equal(cards.length, expected)
    assert.deepEqual(cards.map(card => card.id), messages)
  }
}

import assert from 'node:assert/strict'
import { fork, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempDisposableSync, readFileSync, readdirSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { openVoiceDb } from '../src/budget.ts'
import { goodbye, phraseList } from '../src/fillers.ts'
import { modelConfig, ttsFrameBytes } from '../src/model_config.ts'
import { prepareVoicePhrases, startAssistant } from '../src/main.ts'
import { lab, settings } from './assistant.ts'

test('voice_startup_isolated and voice_external_opt_out', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  const f = lab(dir.path)
  const start = (options: object) => startAssistant({ ...settings, ...options }, f.gateway, f.http, f.models)
  assert.equal(await start({ VOICE_EXTERNAL: '0' }), undefined)
  await assert.rejects(start({ VOICE_HOST: '' }))
  await assert.rejects(start({ VOICE_MODELS: '{"model":"unpriced"}' }))
  await assert.rejects(start({ VOICE_EXPERIMENT_APPROVED: '' }))
  await assert.rejects(start({ VOICE_API_TOKEN: '' }))
  for (const VOICE_LATE_MS of ['-1', '1.5', '']) await assert.rejects(start({ VOICE_LATE_MS }))
  await assert.rejects(prepareVoicePhrases({ ...settings, VOICE_EXTERNAL: '0' }, dir.path, f.http))
  await assert.rejects(prepareVoicePhrases({ ...settings, VOICE_EXPERIMENT_APPROVED: '' }, dir.path, f.http))
  assert.deepEqual(f.calls, [])
  assert.deepEqual(readdirSync(dir.path), [])

  {
    using db = openVoiceDb(dir.path)
    const clips = db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
    const { tts, voice } = modelConfig()
    for (const text of phraseList) clips.run(text, JSON.stringify([tts, voice]), Buffer.alloc(ttsFrameBytes))
  }
  const phrases = await prepareVoicePhrases({ ...settings, DISCORD_BOT_TOKEN: '', VOICE_API_TOKEN: '' }, dir.path, f.http,
    () => ({ async run() { return { text: '', confidence: null } }, close() {} }))
  assert.deepEqual(phrases, { made: 0, skipped: 31, mismatched: 0, remaining: 0 })
  assert.deepEqual(f.calls, [])
})

test('voice_limits_end_the_call', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const start = Date.now()
  t.mock.method(performance, 'now', () => Date.now() - start)
  for (const options of [{ VOICE_MONTHLY_MICROS: '1' }, { VOICE_CALL_MINUTES: '0.01' }]) for (const [frames, departure] of [[0, false], [1, false], [300, false], [300, true]] as const) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    if (frames) {
      using db = openVoiceDb(dir.path)
      const { tts, voice } = modelConfig()
      db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(goodbye, JSON.stringify([tts, voice]), Buffer.alloc(frames * ttsFrameBytes, 7))
    }
    const f = lab(dir.path)
    const countRequests = () => f.calls.filter(c => c === '/v1beta/interactions').length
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
    const voice = await startAssistant({ ...settings, ...options }, f.gateway, f.http, f.models)
    f.join()
    await setImmediate()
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
    assert.equal(f.calls.at(-1), '/api/discord/send')
    const requests = countRequests()
    assert.equal(requests > 0, !options.VOICE_MONTHLY_MICROS)
    assert.equal(report.usage[0]?.limited ?? 0, requests)
  }
  for (const status of [503, 403, undefined]) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path)
    let interrupted = false
    const voice = await startAssistant({ ...settings, VOICE_CALL_MINUTES: '0.2' }, f.gateway,
      (url, init) => interrupted && url.endsWith('/api/users')
        ? status === undefined ? new Promise<Response>(() => {}) : Promise.resolve(new Response(null, { status }))
        : f.http(url, init), f.models)
    f.join()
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
  const voice = await startAssistant(settings, f.gateway, f.http, f.models)
  f.join()
  await assert.rejects(startAssistant(settings, f.gateway, f.http, f.models))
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
    if (req.url === '/api/discord/send') {
      let data = ''
      for await (const chunk of req) data += chunk
      const body = JSON.parse(data)
      if (body.bot === 'command') {
        accepted.resolve(body.content)
        await complete.promise
        answers.push('조사 완료')
      }
    }
    res.end(JSON.stringify(answers))
  })
  text.listen(0, '127.0.0.1')
  await once(text, 'listening')
  const origin = 'http://127.0.0.1:' + (text.address() as { port: number }).port
  const f = lab(dir.path)
  const broken = await startAssistant(settings, f.gateway, f.http, f.models)
  f.join()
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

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
import { startAssistant } from '../src/main.ts'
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
  assert.deepEqual(f.calls, [])
  assert.deepEqual(readdirSync(dir.path), [])
})

test('voice_limits_end_the_call', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  for (const options of [{ VOICE_MONTHLY_MICROS: '1' }, { VOICE_CALL_MINUTES: '0.01' }]) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path)
    const voice = await startAssistant({ ...settings, ...options }, f.gateway, f.http, f.models)
    f.join()
    await setImmediate()
    t.mock.timers.tick(600)
    const report = await voice!.finished
    assert.equal(f.closed(), true)
    assert.equal(f.notices.filter(text => /한도/.test(text)).length, 1)
    assert.equal(f.calls.at(-1), '/api/discord/send')
    const requests = f.calls.filter(c => c === '/v1beta/interactions').length
    assert.equal(requests > 0, !options.VOICE_MONTHLY_MICROS)
    assert.equal(report.usage[0]?.limited ?? 0, requests)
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

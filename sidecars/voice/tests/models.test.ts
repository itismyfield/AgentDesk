import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import http2 from 'node:http2'
import { modelConfig, price, speechVoice, ttsFrameBytes, type InteractionRequest, type SpeechEvent, type VoiceTransport } from '../src/model_config.ts'
import { classify, turnRequest, VoiceScope, type Classified } from '../src/classify.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { voiceTransport } from '../src/transport.ts'
import { answer } from '../src/answer.ts'
import { googleSpeech, synthesize, type SpokenClip } from '../src/tts.ts'

const owner = { generation: 1, userId: 'owner', text: '가벼운 대화', confidence: 0.99 }
const now = Date.UTC(2026, 11, 27)
const usage = { total_input_tokens: 10, total_output_tokens: 20, total_thought_tokens: 100, total_tokens: 130 }
function world(t: TestContext, opts = {}, externalConsent = true) {
  const dir = mkdtempSync(join(tmpdir(), 'voice-budget-'))
  t.after(() => rmSync(dir, { recursive: true }))
  const ledger = openVoiceDb(dir), budget = new VoiceBudget(ledger, opts, () => now)
  t.after(() => ledger.close())
  return { ledger, budget, scope: new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: true, externalConsent }, budget),
    charged: () => Number(ledger.prepare("SELECT sum(micros) AS cost FROM voice_usage WHERE month='2026-12'").get()!.cost) }
}
const event = (event_type: string, extra: object) => ({ event_type, ...extra })
const success = (data: object) => event('interaction.completed', { interaction: { status: 'completed', usage: data } })
const start = (index: number, type: string) => event('step.start', { index, step: { type } })
const delta = (index: number, value: object) => event('step.delta', { index, delta: value })
function sse(...frames: object[]) {
  const bytes = Buffer.from(frames.map(frame => 'data: ' + JSON.stringify(frame) + '\r\n\r\n').join(''))
  const stream = new ReadableStream<Uint8Array>({ start(controller) {
    for (let i = 0; i < bytes.length; i += 13) controller.enqueue(bytes.subarray(i, i + 13))
    controller.close()
  } })
  return new Response(stream, { headers: { 'content-type': 'text/event-stream' } })
}
const spoken = '안녕하세요. 좋은 하루 되세요. 또 봐요!'
const reply = (...parts: string[]) => voiceTransport(async () => sse(start(1, 'model_output'), ...parts.map(text => delta(1, { type: 'text', text })), success(usage)))
const speech = (...events: SpeechEvent[]) => async function* () { yield* events }
const second = { type: 'audio' as const, pcm16: Buffer.alloc(4800) }

test('voice_model_config_contract', async t => {
  const w = world(t), requests: InteractionRequest[] = []
  assert.throws(() => modelConfig({ model: 'unknown' as never }))
  assert.throws(() => price('unknown' as never))
  assert.equal(modelConfig().effort, 'minimal')
  const settings = modelConfig({ model: 'gemini-3.5-flash-lite', effort: 'high' })
  const io = voiceTransport(async (path, body) => {
    assert.equal(path, '/v1beta/interactions?alt=sse')
    requests.push(body as InteractionRequest)
    return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
  })
  const result = await answer(w.scope, owner, settings, { ...io, speech: speech(second) }, () => {}, false)
  assert.deepEqual([result.text, result.audio], [spoken, 'ready'])
  assert.deepEqual(requests.map(x => [x.model, x.generation_config.thinking_level, x.store]), [['gemini-3.5-flash-lite', 'high', false]])
})

test('voice_google_speech_contract', async t => {
  const server = http2.createServer(), seen: { path?: unknown; key?: unknown; body: Buffer }[] = []
  let status = '0'
  const pcm = Buffer.alloc(300, 7)
  server.on('stream', (stream, headers) => {
    const parts: Buffer[] = []
    stream.on('data', part => parts.push(Buffer.from(part))).on('end', () => {
      seen.push({ path: headers[':path'], key: headers['x-goog-api-key'], body: Buffer.concat(parts) })
      stream.respond({ ':status': 200, 'content-type': 'application/grpc' }, { waitForTrailers: true })
      stream.on('wantTrailers', () => stream.sendTrailers({ 'grpc-status': status }))
      if (status === '0') {
        const message = Buffer.concat([Buffer.from([0, 0, 0, 1, 47, 0x0a, 0xac, 0x02]), pcm])
        stream.write(message.subarray(0, 4))
        stream.write(message.subarray(4, 100))
        stream.write(message.subarray(100))
      }
      stream.end()
    })
  })
  server.listen(0, '127.0.0.1')
  await new Promise(resolve => server.once('listening', resolve))
  const { port } = server.address() as { port: number }
  t.after(() => server.close())
  const say = googleSpeech('secret', 'http://127.0.0.1:' + port)
  const read = async () => { const events: SpeechEvent[] = []; for await (const e of say('안녕', AbortSignal.timeout(5000))) events.push(e); return events }
  assert.deepEqual(await read(), [{ type: 'audio', pcm16: pcm }])
  assert.deepEqual([seen[0].path, seen[0].key], ['/google.cloud.texttospeech.v1.TextToSpeech/StreamingSynthesize', 'secret'])
  assert.ok(seen[0].body.includes(speechVoice) && seen[0].body.includes('안녕'))
  status = '8'
  assert.deepEqual(await read(), [{ type: 'error', status: 429, rejected: true }])
  status = '7'
  assert.deepEqual(await read(), [{ type: 'error', status: 502, rejected: true }])
})

test('voice_speech_survives_cancellation_at_monthly_limit_and_serves_the_next_call', async t => {
  const server = http2.createServer()
  server.on('session', session => t.after(() => session.destroy()))
  server.on('stream', stream => {
    stream.on('end', () => {
      stream.respond({ ':status': 200, 'content-type': 'application/grpc', 'grpc-status': '0' })
      stream.end(Buffer.from([0, 0, 0, 0, 4, 10, 2, 1, 2]))
    }).resume()
  })
  server.listen(0, '127.0.0.1')
  await new Promise(resolve => server.once('listening', resolve))
  t.after(() => server.close())
  const { port } = server.address() as { port: number }
  const io = { speech: googleSpeech('test', 'http://127.0.0.1:' + port) }
  const w = world(t, { monthlyMicros: 36_000, onLimit: () => w.scope.leave() })
  w.budget.reserve(speechVoice, 1_000_000)({ inputTokens: 1_000_000, outputTokens: 0, thoughtTokens: 0 })
  assert.deepEqual(await synthesize(w.scope, owner, '가'.repeat(1200), io), { error: 'cancelled' })
  assert.equal(w.charged(), 36_000)
  assert.deepEqual(await synthesize(world(t).scope, owner, '다음', io), { clip: { text: '다음', pcm16: Buffer.from([1, 2]) } })
})

test('voice_speech_cost_counts_characters_and_is_free_up_to_a_million_a_month', async t => {
  const w = world(t), text = '가'.repeat(1000)
  const ask = (event: SpeechEvent) => synthesize(w.scope, owner, text, { speech: speech(event) })
  w.ledger.prepare("INSERT INTO voice_usage(month,call,model,experiment,micros,chars) VALUES('2026-12','before',?,0,0,998500)").run(speechVoice)
  await ask(second)
  assert.equal(w.charged(), 0)
  await ask({ type: 'error', status: 502, rejected: true })
  await ask(second)
  assert.equal(w.charged(), 500 * 30)
  assert.equal(w.budget.usage().find(row => row.model === speechVoice)?.chars, 2000)
})

test('voice_split_answer_contract', async t => {
  const w = world(t), clips: string[] = []
  const io = voiceTransport(async () => sse(start(0, 'thought'), delta(0, { type: 'text', text: 'never speak' }), start(1, 'model_output'),
    delta(1, { type: 'text', text: '안녕하세요. ' }), delta(1, { type: 'text', text: '좋은 하루 되세요. 또 봐요!' }), success(usage)))
  const result = await answer(w.scope, owner, modelConfig(), { ...io, speech: speech(second) }, clip => { if (clip.stream !== 'chunk') clips.push(clip.text) })
  assert.deepEqual(clips, ['안녕하세요. ', '좋은 하루 되세요. 또 봐요!'])
  assert.equal(clips.join(''), result.text)
  assert.equal(result.usage?.thoughtTokens, 100)
  assert.equal(w.charged(), 15 + 120 * 7.5)
})

test('voice_approval_once', async t => {
  const w = world(t), seen: unknown[] = []
  const decide = (intent: string, confidence: number | null = 0.99) => voiceTransport(async (path, body) => {
    assert.equal(path, '/api/decision')
    seen.push(body)
    return Response.json({ answer: intent, confidence, probabilities: {} })
  })
  assert.equal(await classify(w.scope, { ...owner, userId: 'guest' }, decide('status')), undefined)
  assert.equal(await classify(w.scope, { ...owner, confidence: 0.2 }, decide('status')), undefined)
  assert.equal(seen.length, 0)
  for (const [intent, text, route] of [['work', '삭제해', 'approval-draft'], ['approval', '승인할게', 'none']]) {
    const voice = { ...owner, text }
    const result = await classify(w.scope, voice, decide(intent))
    assert.deepEqual(result, { intent, route })
    assert.deepEqual(turnRequest(w.scope, voice, result as Classified), intent === 'approval' ? undefined : { request: text, note: '음성에서 온 요청, 잘못 들었을 수 있음. 글 승인 전 실행하지 않는다.' })
  }
  for (const intent of ['status', 'research', 'stop']) {
    const result = await classify(w.scope, owner, decide(intent))
    assert.deepEqual(result, { intent, route: 'direct' })
    assert.deepEqual(turnRequest(w.scope, owner, result as Classified), intent === 'stop' ? undefined
      : { request: owner.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. 읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다.' })
  }
  const draft = await classify(w.scope, owner, decide('work', 0.8))
  assert.deepEqual(draft, { intent: 'work', route: 'approval-draft' })
  assert.deepEqual(turnRequest(w.scope, owner, draft as Classified), { request: owner.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. 글 승인 전 실행하지 않는다.' })
  assert.equal(await classify(w.scope, { ...owner, confidence: 0.8 }, decide('work', 0.8)), undefined)
  for (const [intent, minimum] of [['status', 0.7], ['chat', 0], ['stop_speaking', 0.5], ['research', 0.7], ['work', 0.8], ['approval', 0.9], ['stop', 0.9], ['not_for_me', 0.9]] as const) {
    assert.equal((await classify(w.scope, owner, decide(intent, minimum)))?.intent, intent)
    for (const unsure of [minimum - 0.01, 1.01, null]) {
      assert.deepEqual(await classify(w.scope, owner, decide(intent, unsure)), { intent: 'chat', route: 'conversation', uncertain: intent })
    }
  }
  w.scope.leave()
  assert.equal(await classify(w.scope, owner, decide('status')), undefined)
  const denied = world(t, {}, false)
  assert.equal(await classify(denied.scope, owner, decide('status')), undefined)
  const unverified = new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: false, externalConsent: true }, w.budget)
  assert.equal(await classify(unverified, owner, decide('status')), undefined)
})

test('voice_normal_month_survives_classification_and_interrupted_answers', async t => {
  const w = world(t)
  const chat = voiceTransport(async () => Response.json({ answer: 'chat', confidence: 0.99 }))
  for (let i = 0; i < 13; i++) {
    const interruption = new AbortController()
    const result = await answer(w.scope, owner, modelConfig(), { ...voiceTransport(async () => {
      interruption.abort()
      return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }))
    }), speech: speech(second) }, () => {}, true, interruption.signal)
    assert.equal(result.audio, 'cancelled')
  }
  for (let i = 0; i < 400; i++) assert.deepEqual(await classify(w.scope, owner, chat), { intent: 'chat', route: 'conversation' })
})

test('voice_budget_reserves_before_send_and_survives_restart', t => {
  const w = world(t, { monthlyMicros: 1_700_000 })
  const settled = w.budget.reserve('gemini-helium', 1_000_000)
  const fresh = new VoiceBudget(w.ledger, { monthlyMicros: 1_700_000 }, () => now)
  assert.throws(() => fresh.reserve('gemini-helium', 1_000_000))
  settled({ inputTokens: 1, outputTokens: 2, thoughtTokens: 100 })
  assert.equal(w.charged(), Math.ceil(1.5 + 102 * 7.5))
  settled({ inputTokens: 0, outputTokens: 0, thoughtTokens: 0 })
  assert.equal(w.charged(), 767)
  const expired = new VoiceBudget(w.ledger, { callMs: 1 }, (() => { let n = now; return () => n++ })())
  assert.throws(() => expired.reserve('gemini-helium', 1))
})

test('voice limit on second synthesis preserves the written answer without adding a third clip', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), { ...reply(spoken), async *speech(text) {
    yield text === '안녕하세요. ' ? second : { type: 'error', status: 429, rejected: true }
  } }, clip => { if (clip.stream !== 'chunk') clips.push(clip.text) })
  assert.deepEqual([result.text, result.completed, result.audio, result.requests, result.rejected], [spoken, true, 'rate-limit', 2, 1])
  assert.deepEqual(clips, ['안녕하세요. '])
})


test('voice_budget_releases_only_confirmed_unprocessed_429', t => {
  const w = world(t)
  const rejected = w.budget.reserve('gemini-helium', 100)
  const reserved = w.charged()
  assert.ok(reserved > 0)
  rejected(undefined, 429, true)
  rejected(undefined, 429, true)
  assert.equal(w.charged(), 0)
  w.budget.reserve('gemini-helium', 100)()
  assert.equal(w.charged(), reserved)
  w.budget.reserve('gemini-helium', 100)(undefined, 429)
  assert.equal(w.charged(), reserved * 2)
  assert.equal(w.budget.usage()[0].limited, 2)
})

test('voice_budget_shared', t => {
  const dir = mkdtempSync(join(tmpdir(), 'voice-shared-'))
  t.after(() => rmSync(dir, { recursive: true }))
  const options = { monthlyMicros: 90, experiment: { approved: true as const, previousMicros: 9_999_900 } }
  const open = (date: number) => {
    const db = openVoiceDb(dir)
    t.after(() => { if (db.isOpen) db.close() })
    return new VoiceBudget(db, options, () => date)
  }
  const first = open(now), second = open(now)
  first.reserve('gemini-decision-2', 600)
  assert.throws(() => second.reserve('gemini-decision-2', 310))
  first.db.close()
  second.db.close()
  assert.throws(() => open(now).reserve('gemini-decision-2', 310))
  const january = open(Date.UTC(2027, 0, 1))
  january.reserve('gemini-decision-2', 400)
  assert.throws(() => january.reserve('gemini-decision-2', 1))
})

test('voice TTS emits a playable chunk before completion and retains frame boundaries', async t => {
  for (const fail of [false, true]) {
    const w = world(t), got = Promise.withResolvers<void>(), release = Promise.withResolvers<void>(), clips: SpokenClip[] = []
    const first = Buffer.alloc(ttsFrameBytes + 1, 1), last = Buffer.alloc(ttsFrameBytes - 1, 2)
    const running = answer(w.scope, owner, modelConfig(), { ...reply(spoken), async *speech() {
      yield { type: 'audio', pcm16: first }
      got.resolve()
      await release.promise
      yield fail ? { type: 'error', status: 429, rejected: false } : { type: 'audio', pcm16: last }
    } }, clip => clips.push(clip), false)
    await got.promise
    try { assert.deepEqual(clips.map(c => [c.stream, c.pcm16]), [['chunk', first.subarray(0, ttsFrameBytes)]]) } finally { release.resolve() }
    assert.equal((await running).audio, fail ? 'rate-limit' : 'ready')
    assert.deepEqual(clips.map(c => c.stream), fail ? ['chunk'] : ['chunk', 'chunk', 'end'])
    if (!fail) assert.deepEqual(Buffer.concat(clips.map(c => c.pcm16)), Buffer.concat([first, last]))
  }
})

test('aborting a streamed reply discards later chunks', async t => {
  const w = world(t), clips: SpokenClip[] = [], stop = new AbortController()
  const got = Promise.withResolvers<void>(), release = Promise.withResolvers<void>()
  const result = answer(w.scope, owner, modelConfig(), { ...reply(spoken), async *speech() {
    yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes) }
    got.resolve()
    await release.promise
    yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes) }
  } }, clip => clips.push(clip), false, stop.signal)
  await got.promise
  stop.abort()
  release.resolve()
  assert.equal((await result).audio, 'cancelled')
  assert.deepEqual(clips.map(c => c.stream), ['chunk'])
})

test('voice_late_classification_becomes_conversation', async t => {
  const w = world(t), deadline = new AbortController()
  t.mock.timers.enable({ apis: ['setTimeout'] })
  t.mock.method(AbortSignal, 'timeout', (ms: number) => { setTimeout(() => deadline.abort(), ms); return deadline.signal })
  const pending = classify(w.scope, owner, voiceTransport((_path, _body, signal) =>
    new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason)))))
  t.mock.timers.tick(3000)
  assert.deepEqual(await pending, { intent: 'chat', route: 'conversation', uncertain: 'unknown' })
})


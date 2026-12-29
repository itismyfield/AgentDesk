import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { modelConfig, price, ttsFrameBytes, ttsModels, type InteractionRequest, type VoiceTransport } from '../src/model_config.ts'
import { classify, turnRequest, VoiceScope, type Classified } from '../src/classify.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { voiceTransport } from '../src/transport.ts'
import { answer } from '../src/answer.ts'
import type { SpokenClip } from '../src/tts.ts'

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
const audio = (request: InteractionRequest) => request.response_format.type !== 'audio' || Number(request.response_format.sample_rate) !== 24000
  ? new Response(null, { status: 400 })
  : sse(start(1, 'model_output'), delta(1, { type: 'audio', data: Buffer.alloc(4800).toString('base64'), mime_type: 'audio/l16', sample_rate: 24000, channels: 1 }), success({ total_input_tokens: 10, total_output_tokens: 3, total_tokens: 13 }))

test('voice_model_config_contract', async t => {
  const w = world(t)
  assert.equal(modelConfig().model, 'gemini-helium')
  assert.equal(modelConfig().effort, 'medium')
  assert.equal(modelConfig().tts, 'gemini-3.8-flash-lite-tts')
  assert.throws(() => modelConfig({ model: 'unknown' as never }))
  assert.throws(() => price('unknown' as never, now))
  const settings = modelConfig({ model: 'gemini-3.5-flash-lite', effort: 'low', tts: 'gemini-3.8-flash-tts', voice: 'Puck' })
  const requests: InteractionRequest[] = []
  const result = await answer(w.scope, owner, settings, voiceTransport(async (path, body) => {
    assert.equal(path, '/v1beta/interactions?alt=sse')
    const request = body as InteractionRequest
    requests.push(request)
    return request.response_format.type === 'text' ? sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage)) : audio(request)
  }), () => {}, false)
  assert.equal(result.text, spoken)
  assert.equal(result.audio, 'ready')
  assert.deepEqual(requests.map(x => [x.model, x.generation_config.thinking_level, x.generation_config.speech_config?.[0].voice]), [
    ['gemini-3.5-flash-lite', 'low', undefined], ['gemini-3.8-flash-tts', undefined, 'Puck'],
  ])
  assert.ok(requests.every(x => !x.store))
  assert.match(JSON.stringify(requests[1].input), /speech_metadata/)
  assert.equal(w.budget.usage().find(r => r.model === settings.tts)?.audio_ms, 100)
  assert.equal(audio({ ...requests[1], response_format: { type: 'audio', mime_type: 'audio/l16', sample_rate: 16000 as never } }).status, 400)
})

test('voice_split_answer_contract', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    if (request.response_format.type === 'audio') return audio(request)
    return sse(start(0, 'thought'), delta(0, { type: 'text', text: 'never speak' }), start(1, 'model_output'),
      delta(1, { type: 'text', text: '안녕하세요. ' }), delta(1, { type: 'text', text: '좋은 하루 되세요. 또 봐요!' }), success(usage))
  }), clip => { if (clip.stream !== 'chunk') clips.push(clip.text) })
  assert.deepEqual(clips, ['안녕하세요. ', '좋은 하루 되세요. 또 봐요!'])
  assert.equal(clips.join(''), result.text)
  assert.equal(result.completed, true)
  assert.equal(result.usage?.thoughtTokens, 100)
  assert.equal(w.charged(), 15 + 120 * 7.5 + 2 * (5 + 3 * 6))
})

test('voice_external_failure', async t => {
  const refused = (code: string) => Response.json({ error: { code, message: 'limited' } }, { status: 429 })
  const streamed = (code: string) => sse(event('error', { error: { code, message: 'limited' } }))
  const { tts } = modelConfig(), other = 'gemini-3.8-flash-tts'
  for (const [reject, code, later] of [[refused, 'rate_limit_exceeded', tts], [refused, 'quota_exceeded', other], [streamed, 'quota_exceeded', other]] as const) {
    const w = world(t), clips: string[] = [], syntheses: string[] = []
    const ask = (scope: VoiceScope) => answer(scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
      const request = body as InteractionRequest
      if (request.response_format.type === 'text') return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
      syntheses.push(request.model)
      return syntheses.length === 1 ? reject(code) : audio(request)
    }), clip => { if (clip.stream !== 'chunk') clips.push(clip.text) })
    const result = await ask(w.scope)
    const daily = code === 'quota_exceeded'
    assert.equal(result.audio, daily ? 'ready' : 'rate-limit')
    assert.equal(result.text, spoken)
    assert.equal(clips.join(''), daily ? spoken : '')
    if (reject === refused) assert.equal(w.charged(), daily ? 915 + 2 * (5 + 3 * 9) : 915)
    assert.deepEqual(syntheses.splice(1), daily ? [other, other] : [])
    assert.deepEqual(syntheses, [tts])
    const recorded = w.budget.usage()
    assert.equal(recorded.find(r => r.model === 'gemini-helium')?.thought, 100)
    assert.equal(recorded.find(r => r.model === tts)!.limited, 1)
    assert.equal(recorded.find(r => r.model === tts)!.generated, 0)
    for (const [day, model] of [[0, later], [86_400_000, tts]] as const) {
      const binding = { ownerId: 'owner', generation: 1, ownerVerified: true, externalConsent: true }
      assert.equal((await ask(new VoiceScope(binding, new VoiceBudget(w.ledger, {}, () => now + day)))).audio, 'ready')
      assert.deepEqual(syntheses.splice(1), [model, model])
    }
    for (const model of [tts, other] as const) w.budget.exhaust(model)
    const reserved = w.budget.usage().length, before = w.charged()
    assert.equal((await ask(w.scope)).audio, 'rate-limit')
    assert.deepEqual([syntheses.length, w.budget.usage().length, w.charged() - before], [1, reserved, 915])
  }
})

test('voice_too_many_requests_switches_synthesis_only_after_the_daily_limit', async t => {
  const { scope } = world(t), settings = modelConfig({ tts: 'gemini-3.8-flash-tts' })
  let period = 'minute'
  const io = voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    if (request.response_format.type === 'text') return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
    if (request.model !== settings.tts) return audio(request)
    const message = `Rate limit exceeded for model ${request.model} (limit: 100 requests per ${period} on Tier 1).`
    return Response.json({ error: { code: 'too_many_requests', message } }, { status: 429 })
  })
  const ask = () => answer(scope, owner, settings, io, () => {}, false)
  assert.equal((await ask()).audio, 'rate-limit')
  period = 'day'
  const same = await ask()
  assert.deepEqual([same.audio, same.requests, same.rejected], ['ready', 2, 1])
  assert.equal((await ask()).audio, 'ready')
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
    const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async () => {
      interruption.abort()
      return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }))
    }), () => {}, true, interruption.signal)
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
  assert.equal(price('gemini-3.8-flash-lite-tts', Date.UTC(2027, 0, 1)).output, 12)
})

test('voice limit on second synthesis preserves the written answer without adding a third clip', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    if (request.response_format.type === 'text') return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
    return JSON.stringify(request.input).includes('안녕하세요. ') ? audio(request) : new Response(null, { status: 429 })
  }), clip => { if (clip.stream !== 'chunk') clips.push(clip.text) })
  assert.equal(result.text, spoken)
  assert.equal(result.completed, true)
  assert.equal(result.audio, 'rate-limit')
  assert.deepEqual(clips, ['안녕하세요. '])
  assert.equal(w.budget.usage().find(r => r.model === modelConfig().tts)?.limited, 1)
  assert.equal(result.requests, 2)
})


test('voice_budget_releases_only_confirmed_unprocessed_429', t => {
  const w = world(t)
  const rejected = w.budget.reserve('gemini-3.8-flash-lite-tts', 100)
  const reserved = w.charged()
  assert.ok(reserved > 0)
  rejected(undefined, 429, true)
  rejected(undefined, 429, true)
  assert.equal(w.charged(), 0)
  w.budget.reserve('gemini-3.8-flash-lite-tts', 100)()
  assert.equal(w.charged(), reserved)
  w.budget.reserve('gemini-3.8-flash-lite-tts', 100)(undefined, 429)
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

test('voice TTS emits a playable chunk before completion, retains frame boundaries and settles once', async t => {
  for (const fail of [false, true]) {
    const w = world(t), got = Promise.withResolvers<void>(), release = Promise.withResolvers<void>()
    const clips: SpokenClip[] = [], requests: InteractionRequest[] = []
    const first = Buffer.alloc(ttsFrameBytes + 1, 1), last = Buffer.alloc(ttsFrameBytes - 1, 2)
    const io: VoiceTransport = {
      decision: async () => ({ status: 400, body: null }),
      async *interaction(_, request) {
        requests.push(request)
        if (request.response_format.type === 'text') {
          yield { type: 'text', text: spoken }
          yield { type: 'complete', usage }
          return
        }
        yield { type: 'audio', pcm16: first }
        got.resolve()
        await release.promise
        if (fail) { yield { type: 'error', status: 429, daily: true }; return }
        yield { type: 'audio', pcm16: last }
        yield { type: 'complete', usage: { total_input_tokens: 10, total_output_tokens: 3, total_tokens: 13 } }
      },
    }
    const running = answer(w.scope, owner, modelConfig(), io, clip => clips.push(clip), false)
    await got.promise
    try {
      assert.equal(clips.length, 1)
      assert.equal(clips[0].stream, 'chunk')
      assert.deepEqual(clips[0].pcm16, first.subarray(0, ttsFrameBytes))
    } finally { release.resolve() }
    const result = await running
    assert.equal(requests.length, 2)
    assert.equal(result.audio, fail ? 'rate-limit' : 'ready')
    const entry = w.budget.usage().find(r => r.model === modelConfig().tts)!
    if (fail) {
      assert.deepEqual(clips.map(c => c.stream), ['chunk'])
      assert.equal(entry.limited, 1)
      assert.equal(entry.generated, 0)
      assert.ok(Number(entry.charged) >= 16_384 * 6)
    } else {
      assert.deepEqual(clips.map(c => c.stream), ['chunk', 'chunk', 'end'])
      assert.deepEqual(Buffer.concat(clips.map(c => c.pcm16)), Buffer.concat([first, last]))
      assert.equal(entry.generated, 1)
      assert.equal(entry.audio_ms, 40)
    }
  }
})

test('voice TTS rejects a mismatched response rate and never plays it', async t => {
  const w = world(t), clips: SpokenClip[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_, body) =>
    (body as InteractionRequest).response_format.type === 'text'
      ? sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
      : sse(start(1, 'model_output'), delta(1, { type: 'audio', data: Buffer.alloc(ttsFrameBytes).toString('base64'), sample_rate: 16000 }), success(usage))),
  clip => clips.push(clip), false)
  assert.equal(result.audio, 'external')
  assert.deepEqual(clips, [])
})

test('aborting a streamed reply discards later chunks while retaining unknown usage', async t => {
  const w = world(t), clips: SpokenClip[] = [], stop = new AbortController()
  const got = Promise.withResolvers<void>(), release = Promise.withResolvers<void>()
  const io: VoiceTransport = {
    decision: async () => ({ status: 400, body: null }),
    async *interaction(_, request) {
      if (request.response_format.type === 'text') {
        yield { type: 'text', text: spoken }
        yield { type: 'complete', usage }
      } else {
        yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes) }
        got.resolve()
        await release.promise
        yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes) }
        yield { type: 'complete', usage }
      }
    },
  }
  const result = answer(w.scope, owner, modelConfig(), io, clip => clips.push(clip), false, stop.signal)
  await got.promise
  stop.abort()
  release.resolve()
  assert.equal((await result).audio, 'cancelled')
  assert.deepEqual(clips.map(c => c.stream), ['chunk'])
  const tts = w.budget.usage().find(r => r.model === modelConfig().tts)!
  assert.equal(tts.generated, 0)
  assert.ok(Number(tts.charged) >= 16_384 * 6)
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

test('voice_daily_trial_budget_survives_restart_and_spares_human_calls', async t => {
  const w = world(t)
  let clock = now, count = 0
  const ask = (trial: boolean) => {
    const options = { trial, callMs: 60000 }
    const budget = new VoiceBudget(w.ledger, options, () => clock)
    const scope = new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: true, externalConsent: true }, budget)
    return answer(scope, owner, modelConfig(), voiceTransport(async (_, body) => {
      const request = body as InteractionRequest
      if (request.response_format.type === 'text') return sse(start(0, 'model_output'), delta(0, { type: 'text', text: spoken }), success(usage))
      count++
      return audio(request)
    }), () => {}, false)
  }
  for (const model of ttsModels) {
    for (let i = 0; i < 59; i++) w.budget.reserve(model, 100)({ inputTokens: 1, outputTokens: 1, thoughtTokens: 0 })
  }
  for (let i = 0; i < 3; i++) await ask(true)
  assert.equal(count, 2)
  assert.deepEqual(ttsModels.map(model => w.budget.available(model)), [40, 40])
  await ask(false)
  assert.equal(count, 3)
  clock += 86400000
  await ask(true)
  assert.equal(count, 4)
})

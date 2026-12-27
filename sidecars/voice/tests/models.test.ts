import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { modelConfig, price, type InteractionRequest } from '../src/model_config.ts'
import { classify, turnRequest, VoiceScope } from '../src/classify.ts'
import { VoiceBudget } from '../src/budget.ts'
import { VoiceStore } from '../src/store.ts'
import { voiceTransport } from '../src/transport.ts'
import { answer } from '../src/answer.ts'

const owner = { generation: 1, userId: 'owner', text: '가벼운 대화', confidence: 0.99 }
const now = Date.UTC(2026, 11, 27)
const usage = { total_input_tokens: 10, total_output_tokens: 20, total_thought_tokens: 100, total_tokens: 130 }
function world(t: TestContext, opts = {}, externalConsent = true) {
  const dir = mkdtempSync(join(tmpdir(), 'voice-budget-'))
  const ledger = new VoiceStore(dir,'fixture','fixture'), budget = new VoiceBudget(ledger, opts, () => now)
  t.after(() => { ledger.close(); rmSync(dir, { recursive: true }) })
  return { ledger, budget, scope: new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: true, externalConsent }, budget),
    totals: () => ledger.stats('2026-12') }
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
const audio = () => sse(start(1, 'model_output'), delta(1, { type: 'audio', data: Buffer.alloc(3200).toString('base64'), mime_type: 'audio/l16', sample_rate: 16000, channels: 1 }), success({ total_input_tokens: 10, total_output_tokens: 3, total_tokens: 13 }))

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
    return request.response_format.type === 'text' ? sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage)) : audio()
  }), () => {}, false)
  assert.equal(result.text, spoken)
  assert.deepEqual(requests.map(x => [x.model, x.generation_config.thinking_level, x.generation_config.speech_config?.[0].voice]), [
    ['gemini-3.5-flash-lite', 'low', undefined], ['gemini-3.8-flash-tts', undefined, 'Puck'],
  ])
  assert.ok(requests.every(x => !x.store))
})

test('voice_split_answer_contract', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    if (request.response_format.type === 'audio') return audio()
    return sse(start(0, 'thought'), delta(0, { type: 'text', text: 'never speak' }), start(1, 'model_output'),
      delta(1, { type: 'text', text: '안녕하세요. ' }), delta(1, { type: 'text', text: '좋은 하루 되세요. 또 봐요!' }), success(usage))
  }), clip => clips.push(clip.text))
  assert.deepEqual(clips, ['안녕하세요. ', '좋은 하루 되세요. 또 봐요!'])
  assert.equal(clips.join(''), result.text)
  assert.equal(result.completed, true)
  assert.equal(result.usage?.thoughtTokens, 100)
  assert.equal(w.totals().charged, 15 + 120 * 7.5 + 2 * (5 + 3 * 6))
})

test('voice_external_failure', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    return request.response_format.type === 'audio' ? new Response(null, { status: 429 })
      : sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
  }), clip => clips.push(clip.text))
  assert.equal(result.audio, 'rate-limit')
  assert.equal(result.text, spoken)
  assert.deepEqual(clips, [])
  assert.equal(w.scope.synthesisRateLimits, 1)
  assert.ok(w.totals().charged >= 915 + 16_384 * 6)
})

test('voice_approval_once', async t => {
  const w = world(t), seen: unknown[] = []
  const decide = (intent: string, confidence = 0.99) => voiceTransport(async (path, body) => {
    assert.equal(path, '/api/decision')
    seen.push(body)
    return Response.json({ answer: intent, confidence, probabilities: {} })
  })
  assert.equal(await classify(w.scope, { ...owner, userId: 'guest' }, decide('status')), undefined)
  assert.equal(await classify(w.scope, { ...owner, confidence: 0.2 }, decide('status')), undefined)
  assert.equal(seen.length, 0)
  for (const [intent, text] of [['work', '삭제해'], ['approval', '응, 해']]) {
    const voice = { ...owner, text }
    const result = await classify(w.scope, voice, decide(intent))
    assert.equal(result?.route, 'approval-draft')
    assert.deepEqual(turnRequest(w.scope, voice, result!), { request: text, note: '음성에서 온 요청, 잘못 들었을 수 있음. 글 승인 전 실행하지 않는다.' })
  }
  for (const intent of ['status', 'research', 'stop']) {
    const result = await classify(w.scope, owner, decide(intent))
    assert.deepEqual(result, { intent, route: 'direct' })
    assert.deepEqual(turnRequest(w.scope, owner, result!), intent === 'stop' ? undefined
      : { request: owner.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. 읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다.' })
    assert.equal((await classify(w.scope, owner, decide(intent, 0.4)))?.route, 'approval-draft')
  }
  w.scope.leave()
  assert.equal(await classify(w.scope, owner, decide('status')), undefined)
  const denied = world(t, {}, false)
  assert.equal(await classify(denied.scope, owner, decide('status')), undefined)
  const unverified = new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: false, externalConsent: true }, w.budget)
  assert.equal(await classify(unverified, owner, decide('status')), undefined)
})

test('voice_normal_month_does_not_refund_unmeasured_interrupted_answers', async t => {
  const w = world(t)
  const rate = price('gemini-helium', now), maximum = Math.ceil(rate.maxInput*rate.input+rate.maxOutput*rate.output)
  let posts = 0
  for (let i = 0; i < 13; i++) {
    const interruption = new AbortController()
    const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async () => {
      ++posts; interruption.abort()
      return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }))
    }), () => {}, true, interruption.signal)
    assert.equal(result.audio, 'cancelled')
  }
  assert.equal(posts,12)
  assert.equal(w.totals().unconfirmed,12*maximum)
  assert.equal(w.totals().actual,0)
  assert.equal(await classify(w.scope, owner, voiceTransport(async () => {
    throw new Error('budget must stop before provider call')
  })),undefined)
})

test('voice_budget_reserves_before_send_and_survives_restart', t => {
  const w = world(t, { monthlyMicros: 1_700_000 })
  const settled = w.budget.reserve('gemini-helium')
  const fresh = new VoiceBudget(w.ledger, { monthlyMicros: 1_700_000 }, () => now)
  assert.throws(() => fresh.reserve('gemini-helium'))
  settled({ inputTokens: 1, outputTokens: 2, thoughtTokens: 100 })
  assert.equal(w.totals().charged, Math.ceil(1.5 + 102 * 7.5))
  settled({ inputTokens: 0, outputTokens: 0, thoughtTokens: 0 })
  assert.equal(w.totals().charged, 767)
  const expired = new VoiceBudget(w.ledger, { callMs: 1 }, (() => { let n = now; return () => n++ })())
  assert.throws(() => expired.reserve('gemini-helium'))
  assert.equal(price('gemini-3.8-flash-lite-tts', Date.UTC(2027, 0, 1)).output, 12)
})

test('voice limit on second synthesis preserves the written answer without adding a third clip', async t => {
  const w = world(t), clips: string[] = []
  const result = await answer(w.scope, owner, modelConfig(), voiceTransport(async (_path, body) => {
    const request = body as InteractionRequest
    if (request.response_format.type === 'text') return sse(start(1, 'model_output'), delta(1, { type: 'text', text: spoken }), success(usage))
    return request.input === '안녕하세요. ' ? audio() : new Response(null, { status: 429 })
  }), clip => clips.push(clip.text))
  assert.equal(result.text, spoken)
  assert.equal(result.completed, true)
  assert.equal(result.audio, 'rate-limit')
  assert.deepEqual(clips, ['안녕하세요. '])
  assert.equal(w.scope.synthesisRateLimits, 1)
})

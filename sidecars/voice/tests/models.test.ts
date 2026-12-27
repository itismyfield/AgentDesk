import assert from 'node:assert/strict'
import { ReadableStream } from 'node:stream/web'
import { test } from 'node:test'
import { answer } from '../src/answer.ts'
import { classify } from '../src/classify.ts'
import { createModels, gemini, type Usage } from '../src/model_config.ts'
import type { Clip } from '../src/spoken_history.ts'
import { playback } from '../bench/playback.ts'

function stream(deltas: object[], thoughts = 0) {
  const usage = { total_input_tokens: 80, total_output_tokens: 20, total_thought_tokens: thoughts }
  const events = [
    ...deltas.map(delta => ({ event_type: 'step.delta', delta })),
    { event_type: 'interaction.completed', interaction: { status: 'completed', usage } },
  ]
  return new Response(events.map(data => 'data: ' + JSON.stringify(data) + '\r\n\r\n').join(''))
}

const reply = () => stream([
  { type: 'thought_summary', content: { text: '비공개' } },
  { type: 'text', text: '버전 3.' }, { type: 'text', text: '5야. ' },
  { type: 'text', text: '준비됐어. 시작할까?' },
], 1000)

const audio = (id: number) => stream([{ type: 'audio', data: Buffer.alloc(1920, id).toString('base64') }])
const offline = () => () => {}
const speaker = (say: (clip: Clip) => void) => ({ say, cancel() {}, signal: new AbortController().signal })

test('voice_model_config_contract', async () => {
  const usage: Usage[] = []
  const models = createModels(() => item => usage.push(item), {
    provider: 'comparison', model: 'gemini-3.5-flash-lite', effort: 'low',
    engine: 'gemini-3.8-flash-tts', voice: 'Kore',
  }, {
    comparison: gemini('fixture', async (_, init) => {
      const body = JSON.parse(String(init?.body))
      return body.model === 'gemini-3.5-flash-lite' && body.generation_config.thinking_level === 'low'
        ? stream([{ type: 'text', text: '됐어.' }]) : new Response(null, { status: 400 })
    }),
    gemini: gemini('fixture', async (_, init) => {
      const body = JSON.parse(String(init?.body))
      return body.model === 'gemini-3.8-flash-tts' && body.generation_config.speech_config[0].voice === 'Kore'
        ? audio(1) : new Response(null, { status: 400 })
    }),
  })
  const clips: Clip[] = []
  await answer(models, '준비됐어?', speaker(c => clips.push(c)))
  assert.equal(clips[0].text, '됐어.')
  assert.equal(usage.find(u => u.model === models.engine)?.audioSeconds, 0.04)
  assert.throws(() => createModels(offline, { model: 'unknown' }))
  assert.throws(() => createModels(offline, { engine: 'unknown' }))
})

test('voice_split_answer_contract', async () => {
  const usage: Usage[] = []
  const clips: Clip[] = []
  let finish: () => void
  const incremental = new Response(new ReadableStream<Uint8Array>({
    start(controller) {
      const emit = (event: object) => controller.enqueue(Buffer.from('data: ' + JSON.stringify(event) + '\n\n'))
      const delta = (text: string) => emit({ event_type: 'step.delta', delta: { type: 'text', text } })
      delta('버전 3.')
      delta('5야.')
      finish = () => {
        delta(' 준비됐어. 시작할까?')
        emit({ event_type: 'interaction.completed', interaction: {
          status: 'completed', usage: { total_input_tokens: 80, total_output_tokens: 20, total_thought_tokens: 1000 },
        } })
        controller.close()
      }
    },
  }))
  const models = createModels(() => item => usage.push(item), {}, {
    gemini: gemini('fixture', async (_, init) => {
      const body = JSON.parse(String(init?.body))
      if (body.model === 'gemini-helium' && body.generation_config.thinking_level === 'medium') return incremental
      if (body.model === 'gemini-3.8-flash-lite-tts') return audio(body.input === '버전 3.5야.' ? 1 : 2)
      return new Response(null, { status: 400 })
    }),
  })
  const text = await answer(models, '버전은?', speaker(c => {
    if (!clips.length) finish()
    clips.push(c)
  }))
  assert.equal(text, '버전 3.5야. 준비됐어. 시작할까?')
  assert.deepEqual(clips.map(c => [c.text, c.pcm16.length, c.pcm16[0]]), [
    ['버전 3.5야.', 1280, 1], ['준비됐어. 시작할까?', 1280, 2],
  ])
  const generation = usage.find(u => u.model === models.model)!
  assert.equal(generation.thoughts, 1000)
  assert.equal(generation.usd, (80 * 1.5 + 1020 * 7.5) / 1e6)
})

test('voice_external_failure', async () => {
  const f = playback()
  const models = createModels(offline, {}, {
    gemini: gemini('fixture', async (_, init) => {
      const body = JSON.parse(String(init?.body))
      if (body.model === 'gemini-helium') return reply()
      if (body.input === '버전 3.5야.') return audio(3)
      f.send(1)
      return new Response(null, { status: 429 })
    }),
  })
  const text = await answer(models, '버전은?', f.player.begin())
  f.send(20)
  assert.equal(text, '버전 3.5야. 준비됐어. 시작할까?')
  assert.equal(models.rateLimits, 1)
  assert.deepEqual(f.heard, [3])
})

test('voice_approval_once', async () => {
  const request = { base: 'http://localhost', owner: true, pending: false, reserve: offline }
  const decision = (confidence: number): typeof fetch => async (url, init) => {
    const body = JSON.parse(String(init?.body))
    if (String(url) !== 'http://localhost/api/decision' || init?.method !== 'POST' ||
        body.format !== 'choice' || !body.options.some(([k]: string[]) => k === 'read')) return new Response(null)
    return Response.json({ answer: 'read', confidence })
  }
  const low = await classify('삭제해', request, decision(0.2))
  assert.equal(low.route, 'approval')
  const spoken = await classify('응, 해', { ...request, pending: low.route === 'approval' }, decision(1))
  assert.equal(spoken.route, 'ignore')
  assert.equal((await classify('찾아줘', { ...request, owner: false }, decision(1))).route, 'ignore')
  assert.equal((await classify('삭제해', request, async () => new Response(null, { status: 503 }))).route, 'approval')
  const read = await classify('기록 찾아줘', request, decision(0.99))
  assert.equal(read.route, 'read')
  assert.match(read.post, /읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다/)
})

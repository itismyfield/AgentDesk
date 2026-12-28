import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { voicePlayer } from '../src/player.ts'
import { fillerCache, fillerCycle } from '../src/fillers.ts'
import { ttsFrameBytes } from '../src/model_config.ts'
import type { VoiceFrame } from '../src/events.ts'

function fixture(t: TestContext) {
  t.mock.timers.enable({ apis: ['setTimeout'], now: 0 })
  const played: VoiceFrame[] = []
  const phrases: string[] = []
  let stops = 0
  const clip = (text: string) => ({ text, pcm16: Buffer.alloc(1280, 7) })
  const heard: string[] = []
  const call = { play(frame: VoiceFrame) { played.push(frame); return true }, stopPlayback() { stops++ }, leave() {} }
  const player = { ...voicePlayer(call, text => { phrases.push(text); return clip(text).pcm16 }, 1500, text => heard.push(text)), history: () => heard.join(' ') }
  player.observe({ type: 'joined', generation: 1 })
  const observe = (type: 'speechStart' | 'speechEnd') => player.observe({ type, generation: 1, userId: 'one' })
  const progress = (acceptedBytes: number) => player.observe({ type: 'playbackProgress', generation: 1, userId: 'one', acceptedBytes })
  const ended = () => player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'finished' })
  const finish = () => { progress(played.at(-1)!.pcm16.length); ended() }
  const start = () => player.classified('check', 1, 'one')!
  const answer = (id: number, text: string) => player.answer(clip(text), 1, 'one', id)
  return { player, played, phrases, start, observe, progress, finish, answer, stops: () => stops }
}

test('first filler immediately, two bounded late fillers, no repeated group choice before exhaustion', t => {
  const f = fixture(t)
  f.start()
  assert.equal(f.played.length, 1)
  f.finish()
  t.mock.timers.tick(1499)
  assert.equal(f.played.length, 1)
  t.mock.timers.tick(1)
  assert.equal(f.played.length, 2)
  f.finish()
  t.mock.timers.tick(7999)
  assert.equal(f.played.length, 2)
  t.mock.timers.tick(1)
  assert.equal(f.played.length, 3)
  f.finish()
  t.mock.timers.tick(60000)
  assert.equal(f.played.length, 3)
  const pick = fillerCycle()
  for (const [group, count] of [['check', 7], ['think', 7], ['work', 6], ['late', 10]] as const) {
    const texts = Array.from({ length: count }, () => pick(group, text => text)!.text)
    assert.equal(new Set(texts).size, count)
    assert.equal(pick(group, () => undefined), undefined)
    assert.equal(pick(group, text => text)!.text, texts[0])
  }
})

test('answer waits for the filler to finish; stop emits no filler', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '답변')
  assert.equal(f.played.length, 1)
  f.finish()
  assert.equal(f.played.length, 2)
  f.finish()
  assert.equal(f.player.history(), '답변')
  t.mock.timers.tick(60000)
  f.player.classified('stop', 1, 'one')
  assert.equal(f.played.length, 2)
})

test('speech pauses at accepted PCM offset; cough resumes; genuine speech drops remaining chunks and stale synthesis', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '첫 문장')
  f.answer(id, '둘째 문장')
  f.finish()
  f.finish()
  f.progress(640)
  const speech = f.observe('speechStart')!
  assert.equal(f.stops(), 1)
  const newer = f.observe('speechStart')!
  f.player.speechDecision(1, speech, 'backchannel')
  assert.equal(f.played.length, 3)
  f.player.speechDecision(1, newer, 'cough')
  assert.equal(f.played.at(-1)!.pcm16.length, 640)
  const genuine = f.observe('speechStart')!
  f.player.speechDecision(1, genuine, 'continued')
  f.answer(id, '늦은 문장')
  assert.equal(f.played.length, 4)
  assert.equal(f.player.history(), '첫 문장')
})

test('reconnect and leave discard voice queue and history does not accept stale events', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '첫 문장')
  f.finish()
  f.finish()
  f.player.observe({ type: 'reconnecting', generation: 1, attempt: 1 })
  f.player.observe({ type: 'joined', generation: 2 })
  f.answer(id, '지난 연결')
  f.player.observe({ type: 'left', generation: 1 })
  assert.equal(f.player.history(), '첫 문장')
  f.player.observe({ type: 'left', generation: 2 })
  assert.equal(f.player.history(), '첫 문장')
  assert.equal(f.played.length, 2)
})

test('filler cache refreshes on model or voice change and refuses unverified clips', async () => {
  const cache = fillerCache()
  let made = 0
  const make = async (_text: string) => { made++; return Buffer.alloc(640) }
  assert.equal(await cache.prepare('model', 'voice', make, async () => true), true)
  assert.equal(made, 30)
  assert.equal(await cache.prepare('model', 'voice', make, async () => true), true)
  assert.equal(made, 30)
  assert.equal(await cache.prepare('model', 'new', make, async () => false), false)
  assert.equal(cache.read('응, 잠깐 확인해볼게.'), undefined)
  assert.equal(await cache.prepare('model', 'new', make, async () => true), true)
  assert.equal(made, 61)
})

test('possible playback echo is only marked while a matching clip is active or paused', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '지금 상태를 차근차근 확인해볼게.')
  f.finish()
  assert.equal(f.player.echoCandidate('지금 상태를 차근차근 확인해볼게'), true)
  assert.equal(f.player.echoCandidate('멈춰'), false)
  assert.equal(f.player.echoCandidate('새 요청을 적어줘'), false)
  const speech = f.observe('speechStart')!
  assert.equal(f.player.echoCandidate('지금 상태를 차근차근 확인해볼게'), true)
  f.player.speechDecision(1, speech, 'continued')
  assert.equal(f.player.echoCandidate('지금 상태를 차근차근 확인해볼게'), false)
})

test('streamed text is acknowledged only after all audio and the final marker are sent', t => {
  const f = fixture(t), text = '완료된 문장'
  const play = f.player.stream(1, 'one')
  play({ text, pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  f.finish()
  assert.equal(f.player.history(), '')
  play({ text, pcm16: Buffer.alloc(0), stream: 'end' })
  assert.equal(f.player.history(), '')
  f.finish()
  assert.equal(f.player.history(), text)
  play.close()
  const next = f.player.stream(1, 'one')
  next({ text: '중단', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  f.progress(120)
  const id = f.observe('speechStart')!
  f.player.speechDecision(1, id, 'continued')
  const count = f.played.length
  next({ text: '중단', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  next({ text: '중단', pcm16: Buffer.alloc(0), stream: 'end' })
  assert.equal(f.played.length, count)
  assert.equal(f.player.history(), text)
  const missing = f.player.stream(1, 'one')
  missing({ text: '미확인', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  f.player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'finished' })
  missing({ text: '미확인', pcm16: Buffer.alloc(0), stream: 'end' })
  assert.equal(f.player.history(), text)
})

test('a concurrent stream cannot interleave with playback gaps in the current sentence', t => {
  const f = fixture(t), a = f.player.stream(1, 'one'), b = f.player.stream(1, 'one')
  a({ text: '먼저', pcm16: Buffer.alloc(ttsFrameBytes, 1), stream: 'chunk' })
  f.finish()
  b({ text: '다음', pcm16: Buffer.alloc(ttsFrameBytes, 2), stream: 'chunk' })
  b({ text: '다음', pcm16: Buffer.alloc(0), stream: 'end' })
  b.close()
  assert.equal(f.played.length, 1)
  a({ text: '먼저', pcm16: Buffer.alloc(ttsFrameBytes, 3), stream: 'chunk' })
  f.finish()
  a({ text: '먼저', pcm16: Buffer.alloc(0), stream: 'end' })
  a.close()
  f.finish()
  assert.equal(f.player.history(), '먼저')
  assert.equal(f.played.at(-1)!.pcm16[0], 2)
  f.finish()
  f.finish()
  assert.equal(f.player.history(), '먼저 다음')
})

test('a sentence waiting for its next chunk stays current and releases the call when cut short', t => {
  const f = fixture(t), text = '지금 상태를 차근차근 확인해볼게.'
  const chunk = { text, pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' as const }
  const failed = f.player.stream(1, 'one')
  failed(chunk)
  f.finish()
  assert.equal(f.player.playing(), text)
  assert.equal(f.player.echoCandidate(text), true)
  assert.equal(f.stops(), 0)
  failed.close()
  assert.equal(f.player.playing(), '')
  assert.ok(f.stops() > 0)
  for (const cut of [() => f.observe('speechStart'), () => f.player.classified('stop', 1, 'one')]) {
    f.player.stream(1, 'one')(chunk)
    f.finish()
    const before = f.stops()
    const id = cut() ?? f.observe('speechStart')!
    assert.ok(f.stops() > before)
    f.player.speechDecision(1, id, 'continued')
    assert.equal(f.player.playing(), '')
  }
})

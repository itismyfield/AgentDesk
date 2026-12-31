import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { voicePlayer } from '../src/player.ts'
import { preparePhrases, phraseClips, phraseList } from '../src/fillers.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { ttsFrameBytes, type SpeechEvent } from '../src/model_config.ts'
import type { VoiceFrame } from '../src/events.ts'

function fixture(t: TestContext) {
  t.mock.timers.enable({ apis: ['setTimeout'], now: 0 })
  const played: VoiceFrame[] = []
  let stops = 0
  const clip = (text: string) => ({ text, pcm16: Buffer.alloc(1280, 7) })
  const heard: string[] = [], pauses: unknown[][] = []
  const call = { play(frame: VoiceFrame) { played.push(frame); return true }, stopPlayback() { stops++ }, leave() {} }
  const player = { ...voicePlayer(call, text => clip(text).pcm16, undefined, text => heard.push(text), undefined,
    { settled: ({ reason, pausedMs, resumedMs }) => pauses.push([reason, pausedMs, resumedMs]) }), history: () => heard.join(' ') }
  player.observe({ type: 'joined', generation: 1 })
  const observe = (type: 'speechStart' | 'speechEnd') => player.observe({ type, generation: 1, userId: 'one' })
  const progress = (acceptedBytes: number) => player.observe({ type: 'playbackProgress', generation: 1, userId: 'one', acceptedBytes })
  const ended = () => player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'finished' })
  const finish = () => { progress(played.at(-1)!.pcm16.length); ended() }
  const start = () => player.stream(1, 'one')
  const answer = (play: ReturnType<typeof start>, text: string) => play(clip(text))
  return { pauses, player, played, call, start, observe, progress, finish, answer, stops: () => stops }
}

test('an interrupted clip keeps every sentence already sent', t => {
  const f = fixture(t), play = f.player.stream(1, 'one')
  f.answer(play, '하나야. 둘이야. 셋이야. 넷이야.')
  f.progress(1200)
  const id = f.observe('speechStart')!
  f.player.speechDecision(1, id, 'continued')
  assert.match(f.player.history(), /셋이야\./)
  assert.match(f.player.history(), /\(말하다가 끊김\)$/)
  const next = f.player.stream(1, 'one'), text = '하나야. 둘이야. 셋이야. 넷이야.'
  next({ text, pcm16: Buffer.alloc(960), stream: 'chunk' })
  next({ text, pcm16: Buffer.alloc(1920), stream: 'chunk' })
  next({ text, pcm16: Buffer.alloc(480), stream: 'end' })
  f.finish()
  f.progress(960)
  f.player.speechDecision(1, f.observe('speechStart')!, 'continued')
  assert.equal(f.player.history(), text + ' (말하다가 끊김) 하나야. 둘이야. 셋이야. (말하다가 끊김)')
})

test('speech pauses at accepted PCM offset; cough resumes; genuine speech drops remaining chunks and stale synthesis', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '첫 문장')
  f.answer(id, '둘째 문장')
  f.finish()
  f.progress(640)
  const before = f.stops()
  const speech = f.observe('speechStart')!
  assert.ok(f.stops() > before)
  const newer = f.observe('speechStart')!
  f.player.speechDecision(1, speech, 'backchannel')
  assert.equal(f.played.length, 2)
  f.player.speechDecision(1, newer, 'cough')
  assert.equal(f.played.at(-1)!.pcm16.length, 640)
  const genuine = f.observe('speechStart')!
  f.player.speechDecision(1, genuine, 'continued')
  f.answer(id, '늦은 문장')
  assert.equal(f.played.length, 3)
  assert.equal(f.player.history(), '첫 문장 둘째 문장 (말하다가 끊김)')
})

test('a pause between two chunks of one sentence is recorded where it stopped and resumed', t => {
  const f = fixture(t), play = f.start(), pcm16 = Buffer.alloc(10 * ttsFrameBytes, 1)
  for (let i = 0; i < 2; i++) play({ text: '한 문장', pcm16, stream: 'chunk' })
  f.finish()
  f.player.speechDecision(1, f.observe('speechStart')!, 'backchannel')
  f.progress(ttsFrameBytes)
  assert.deepEqual(f.pauses, [['backchannel', 200, 200]])
})

test('a pause counts as resumed only once sound is sent again', t => {
  const f = fixture(t), pcm16 = Buffer.alloc(10 * ttsFrameBytes, 1)
  f.start()({ text: '한 문장', pcm16 })
  f.progress(ttsFrameBytes)
  f.player.speechDecision(1, f.observe('speechStart')!, 'cough')
  assert.equal(f.played.at(-1)!.pcm16.length, 9 * ttsFrameBytes)
  f.player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'failed' })
  assert.deepEqual(f.pauses, [['sound', 20, null]])
})

test('a pause keeps the cause of the sound that stopped it when a later question drops the reply', t => {
  for (const order of [[0, 1], [1, 0]]) {
    const f = fixture(t), pcm16 = Buffer.alloc(10 * ttsFrameBytes, 1)
    f.start()({ text: '한 문장', pcm16 })
    f.progress(ttsFrameBytes)
    const ids = [f.observe('speechStart')!, f.observe('speechStart')!]
    for (const i of order) f.player.speechDecision(1, ids[i], i ? 'continued' : 'cough')
    assert.deepEqual(f.pauses, [['sound', 20, null]])
    t.mock.timers.reset()
  }
})

test('reconnect and leave discard voice queue and history does not accept stale events', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '첫 문장')
  f.finish()
  f.player.observe({ type: 'reconnecting', generation: 1, attempt: 1 })
  f.player.observe({ type: 'joined', generation: 2 })
  f.answer(id, '지난 연결')
  f.player.observe({ type: 'left', generation: 1 })
  assert.equal(f.player.history(), '첫 문장')
  f.player.observe({ type: 'left', generation: 2 })
  assert.equal(f.player.history(), '첫 문장')
  assert.equal(f.played.length, 1)
})

test('prepared phrases are kept only when they are heard back as written', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-phrases-'))
  using db = openVoiceDb(dir.path)
  const budget = new VoiceBudget(db), count = phraseList.length
  let text = '', wrong = phraseList[0], refused = false
  const io = { async *speech(input: string): AsyncGenerator<SpeechEvent> {
    text = input
    yield refused ? { type: 'error', status: 429, rejected: true } : { type: 'audio', pcm16: Buffer.alloc(9600, 7) }
  } }
  const prepare = () => preparePhrases(budget, io, async pcm => {
    assert.equal(pcm.length, 6400)
    return { text: text === wrong ? '다른 문장' : text.replace(/[,. ]/g, ''), confidence: null }
  })
  assert.deepEqual(await prepare(), { made: count - 1, skipped: 0, mismatched: 2, remaining: 1 })
  assert.equal(phraseClips(budget).read(wrong), undefined)
  refused = true
  assert.deepEqual(await prepare(), { made: 0, skipped: count - 1, mismatched: 0, remaining: 1 })
  refused = false
  wrong = ''
  assert.deepEqual(await prepare(), { made: 1, skipped: count - 1, mismatched: 0, remaining: 0 })
  assert.deepEqual(await prepare(), { made: 0, skipped: count, mismatched: 0, remaining: 0 })
})

test('possible playback echo is only marked while a matching clip is active or paused', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '지금 상태를 차근차근 확인해볼게.')
  assert.equal(f.player.echoCandidate('지금 상태를 차근차근 확인해볼게'), true)
  assert.equal(f.player.echoCandidate('멈춰'), false)
  assert.equal(f.player.echoCandidate('새 요청을 적어줘'), false)
  f.progress(2)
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
  next({ text: '중단. 미확인.', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  f.progress(ttsFrameBytes - 2)
  const id = f.observe('speechStart')!
  f.player.speechDecision(1, id, 'continued')
  const count = f.played.length
  next({ text: '중단. 미확인.', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  next({ text: '중단. 미확인.', pcm16: Buffer.alloc(0), stream: 'end' })
  assert.equal(f.played.length, count)
  assert.equal(f.player.history(), text + ' 중단. (말하다가 끊김)')
  const missing = f.player.stream(1, 'one')
  missing({ text: '미확인', pcm16: Buffer.alloc(ttsFrameBytes), stream: 'chunk' })
  f.player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'finished' })
  missing({ text: '미확인', pcm16: Buffer.alloc(0), stream: 'end' })
  assert.equal(f.player.history(), text + ' 중단. (말하다가 끊김)')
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
  for (const decision of ['continued', 'stop'] as const) {
    f.player.stream(1, 'one')(chunk)
    f.finish()
    const before = f.stops()
    const id = f.observe('speechStart')!
    assert.ok(f.stops() > before)
    f.player.speechDecision(1, id, decision)
    assert.equal(f.player.playing(), '')
  }
})


import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { VoiceScope } from '../src/classify.ts'
import { synthesize } from '../src/tts.ts'
import { voicePlayer } from '../src/player.ts'
import { preparePhrases, phraseClips, phraseList } from '../src/fillers.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { modelConfig, ttsFrameBytes, ttsModels, type VoiceTransport } from '../src/model_config.ts'
import type { VoiceFrame } from '../src/events.ts'

function fixture(t: TestContext) {
  t.mock.timers.enable({ apis: ['setTimeout'], now: 0 })
  const played: VoiceFrame[] = []
  let stops = 0
  const clip = (text: string) => ({ text, pcm16: Buffer.alloc(1280, 7) })
  const heard: string[] = []
  const call = { play(frame: VoiceFrame) { played.push(frame); return true }, stopPlayback() { stops++ }, leave() {} }
  const player = { ...voicePlayer(call, text => clip(text).pcm16, 1500, text => heard.push(text)), history: () => heard.join(' ') }
  player.observe({ type: 'joined', generation: 1 })
  const observe = (type: 'speechStart' | 'speechEnd') => player.observe({ type, generation: 1, userId: 'one' })
  const progress = (acceptedBytes: number) => player.observe({ type: 'playbackProgress', generation: 1, userId: 'one', acceptedBytes })
  const ended = () => player.observe({ type: 'playbackStopped', generation: 1, userId: 'one', reason: 'finished' })
  const finish = () => { progress(played.at(-1)!.pcm16.length); ended() }
  const start = () => player.stream(1, 'one', undefined, 'check')
  const answer = (play: ReturnType<typeof start>, text: string) => play(clip(text))
  return { player, played, call, start, observe, progress, finish, answer, stops: () => stops }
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
  for (const [group, count] of [['check', 7], ['think', 6], ['work', 5], ['neutral', 2], ['late', 7], ['wait', 3]] as const) {
    const play = () => {
      const reply = f.player.stream(1, 'one', undefined, group === 'late' ? 'think' : group === 'wait' ? 'neutral' : group)
      if (group === 'late' || group === 'wait') { f.finish(); t.mock.timers.tick(1500) }
      const text = f.player.playing()
      f.finish()
      reply.close()
      return text
    }
    const texts = Array.from({ length: count }, play)
    assert.equal(new Set(texts).size, count)
    assert.equal(play(), texts[0])
  }
  const uncached = voicePlayer(f.call, () => undefined)
  uncached.observe({ type: 'joined', generation: 1 })
  uncached.stream(1, 'one', undefined, 'check')
  t.mock.timers.tick(1500)
  assert.equal(uncached.playing(), '')
})

test('a cancelled filler consumes no turn in the audible cycle', t => {
  const f = fixture(t)
  const first = f.start()
  const sent = [f.player.playing()]
  f.finish()
  f.answer(first, '앞 답')
  first.close()
  const next = f.start()
  f.answer(next, '다음 답')
  next.close()
  f.finish()
  f.finish()
  for (let i = 1; i < 7; i++) {
    const reply = f.start()
    sent.push(f.player.playing())
    f.finish()
    reply.close()
  }
  assert.equal(new Set(sent).size, 7)
})

test('a ready answer cuts its filler and skips fillers queued behind an unheard reply', t => {
  const f = fixture(t)
  const id = f.start()
  f.answer(id, '답변')
  id.close()
  assert.equal(f.player.playing(), '답변')
  const next = f.start()
  f.player.speechDecision(1, f.observe('speechStart')!, 'continued')
  f.finish()
  assert.equal(f.player.history(), '답변')
  assert.equal(f.player.playing(), '')
  f.answer(next, '다음')
  next.close()
  f.finish()
  t.mock.timers.tick(60000)
  assert.ok(f.player.idle())
  f.player.speechDecision(1, f.observe('speechStart')!, 'stop')
  assert.ok(f.player.idle())
  assert.equal(f.player.history(), '답변 다음')
})

test('a ready answer follows the audible filler without cutting or replaying it', t => {
  const f = fixture(t), play = f.start(), filler = f.player.playing()
  f.progress(640)
  f.answer(play, '네 개야.')
  play.close()
  assert.equal(f.player.playing(), filler)
  f.finish()
  assert.equal(f.player.playing(), '네 개야.')
  f.finish()
  assert.equal(f.player.history(), filler + ' 네 개야.')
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
  assert.equal(f.played.length, 3)
  f.player.speechDecision(1, newer, 'cough')
  assert.equal(f.played.at(-1)!.pcm16.length, 640)
  const genuine = f.observe('speechStart')!
  f.player.speechDecision(1, genuine, 'continued')
  f.answer(id, '늦은 문장')
  assert.equal(f.played.length, 4)
  assert.equal(f.player.history(), '첫 문장 둘째 문장 (말하다가 끊김)')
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
  assert.equal(f.played.length, 2)
})

test('filler cache refreshes on model or voice change and refuses unverified clips', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-phrases-'))
  using db = openVoiceDb(dir.path)
  let now = Date.UTC(2026, 11, 10), text = '', mismatch = false
  const budget = () => new VoiceBudget(db, {}, () => now)
  const io: VoiceTransport = {
    async decision() { throw new Error('unexpected decision') },
    async *interaction(_, request) {
      text = request.input
      now += 61_000
      yield { type: 'audio', pcm16: Buffer.from(Int16Array.from({ length: 72000 }, (_, i) => 5000 * Math.sin(i / 20)).buffer) }
      yield { type: 'complete', usage: { total_input_tokens: 1, total_output_tokens: 1, total_tokens: 2 } }
    },
  }
  const transcribe = async (pcm: Buffer) => {
    assert.equal(pcm.length, 96000)
    return { text: mismatch && text === phraseList[0] ? '다른 문장' : text.replace(/[,. ]/g, ''), confidence: null }
  }
  const original = modelConfig(), changed = modelConfig({ voice: 'Puck' })
  assert.deepEqual(await preparePhrases(budget(), original, io, transcribe), { made: phraseList.length, skipped: 0, mismatched: 0, remaining: 0 })
  assert.deepEqual(await preparePhrases(budget(), original, io, transcribe), { made: 0, skipped: phraseList.length, mismatched: 0, remaining: 0 })
  assert.ok(phraseClips(budget(), original).read(phraseList[0]))
  assert.equal(phraseClips(budget(), changed).read(phraseList[0]), undefined)
  assert.equal(phraseClips(budget(), modelConfig({ tts: ttsModels[1] })).read(phraseList[0]), undefined)
  mismatch = true
  assert.deepEqual(await preparePhrases(budget(), changed, io, transcribe), { made: phraseList.length - 1, skipped: 0, mismatched: 2, remaining: 1 })
  assert.equal(phraseClips(budget(), changed).read(phraseList[0]), undefined)
  mismatch = false
  assert.deepEqual(await preparePhrases(budget(), changed, io, transcribe), { made: 1, skipped: phraseList.length - 1, mismatched: 0, remaining: 0 })
  assert.ok(phraseClips(budget(), changed).read(phraseList[0]))
  const alternate = modelConfig({ tts: ttsModels[1] }), limited = budget()
  const refused: VoiceTransport = { ...io, async *interaction() { yield { type: 'error', status: 429, rejected: true, daily: true } } }
  assert.deepEqual(await preparePhrases(limited, alternate, refused, transcribe), { made: 0, skipped: 0, mismatched: 0, remaining: phraseList.length })
  assert.equal(limited.usage()[0]?.limited, 1)
  assert.equal(limited.usage().length, 1)
  assert.deepEqual(await preparePhrases(budget(), alternate, io, transcribe), { made: 0, skipped: 0, mismatched: 0, remaining: phraseList.length })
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

test('voice_prepared_and_live_audio_share_style_and_level', async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-audio-'))
  using db = openVoiceDb(dir.path)
  let now = Date.UTC(2026, 11, 10), text = '', bad = true
  const budget = new VoiceBudget(db, { callMs: 4 * 3600000 }, () => now)
  const config = modelConfig()
  const io: VoiceTransport = {
    async decision() { throw new Error() },
    async *interaction(_, request) {
      text = request.input
      now += 61000
      const freq = bad && text === phraseList[1] ? 320 : 200
      if (freq === 320) bad = false
      const pcm = Int16Array.from({ length: 72000 }, (_, i) => (i < 36000 ? 4000 : 8000) * Math.sin(2 * Math.PI * freq * i / 24000))
      yield { type: 'audio', pcm16: Buffer.from(pcm.buffer) }
      yield { type: 'complete', usage: { total_input_tokens: 1, total_output_tokens: 75, total_tokens: 76 } }
    },
  }
  const report = await preparePhrases(budget, config, io, async () => ({ text, confidence: 1 }))
  assert.ok(report.mismatched > 0)
  const samples = phraseClips(budget, config).read(phraseList[1])!
  const scope = new VoiceScope({ ownerId: 'owner', generation: 1, ownerVerified: true, externalConsent: true }, budget)
  const played: Buffer[] = []
  await synthesize(scope, { userId: 'owner', generation: 1, text: '질문', confidence: 1 }, config, '새 답변', io,
    { play: clip => played.push(clip.pcm16) })
  const live = Buffer.concat(played)
  assert.ok(samples.readInt16LE(60) > 4000)
  for (const pos of [60, 72060]) assert.equal(live.readInt16LE(pos), samples.readInt16LE(pos))
  assert.ok(Math.abs(samples.readInt16LE(72060) - 2 * samples.readInt16LE(60)) <= 1)
})

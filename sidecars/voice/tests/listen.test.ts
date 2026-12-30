import assert from 'node:assert/strict'
import childProcess from 'node:child_process'
import { EventEmitter } from 'node:events'
import { PassThrough } from 'node:stream'
import { test, type TestContext } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { listen, localModels, prepareModels, type Transcript } from '../src/listen.ts'

const draft = (text: string) => ({ text, confidence: 0.95 })

async function room(t: TestContext, overrides: {
  detect?: (pcm: Buffer) => Promise<[number, Buffer][]>
  end?: (pcm: Buffer) => Promise<boolean>
  transcribe?: (pcm: Buffer) => Promise<Transcript>
  classify?: (text: string) => Promise<string>
  playing?: () => string
} = {}) {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  const local: string[] = [], external: string[] = [], output: string[] = [], acceptedAt: number[] = [], settledAt: number[] = []
  const receive = listen('owner', {
    playing: overrides.playing ?? (() => ''),
    speech() { return () => { settledAt.push(Date.now()) } },
    record: turn => local.push(turn.userId + '/' + turn.text),
    classify(text) {
      external.push(text)
      return overrides.classify?.(text) ?? Promise.resolve('작업')
    },
    accept(turn, intent, settle) { acceptedAt.push(Date.now()); output.push(turn.text + '/' + intent); settle() },
    failed: () => output.push('사용 불가'),
  }, prepareModels({
    detect: overrides.detect ?? (async pcm => pcm.length ? [[Number(pcm.some(Boolean)), pcm]] : []),
    end: overrides.end ?? (async () => true),
    transcribe: overrides.transcribe ?? (async () => draft('작업 42 확인')),
    close() {},
  }))
  await receive({ type: 'joined', generation: 1 })
  return {
    local, external, output, receive, acceptedAt, settledAt,
    async say(userId = 'owner', pcm16 = Buffer.alloc(640, 12)) {
      await receive({ type: 'frame', generation: 1, userId, pcm16 })
      await receive({ type: 'speechEnd', generation: 1, userId })
      t.mock.timers.tick(1000)
      await setImmediate()
    },
  }
}

test('voice_only_initial_model_preparation_accepts_a_25_second_response', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  t.mock.method(childProcess, 'spawn', (_: string, args: string[]) => {
    const stdin = new PassThrough(), stdout = new PassThrough(), stderr = new PassThrough()
    const reply = args.at(-1) === 'vad' ? [] : args.at(-1) === 'end' ? true : draft('')
    stdin.on('data', () => setTimeout(() => stdout.write(JSON.stringify(reply) + '\n'), 25_000))
    return Object.assign(new EventEmitter(), { stdin, stdout, stderr, exitCode: null, kill() { stdout.destroy() } })
  })
  const { local, ready } = prepareModels(localModels())
  t.after(local.close)
  t.mock.timers.tick(25_000)
  await assert.doesNotReject(ready)
  const turn = local.transcribe(Buffer.alloc(640, 12))
  t.mock.timers.tick(25_000)
  await assert.rejects(turn, /voice model unavailable/)
})

test('voice_model_that_cannot_load_stops_preparation_with_its_reason', async t => {
  const spawn = childProcess.spawn
  t.mock.method(childProcess, 'spawn', (_: string, args: string[], options: childProcess.SpawnOptions) => spawn('python3', ['-c', args.at(-1) === 'transcribe'
    ? 'raise RuntimeError("TinyASR 파일이 없습니다: /models/ko.tzf")' : 'import sys\nfor line in sys.stdin: pass'], options))
  const { local, ready } = prepareModels(localModels())
  t.after(local.close)
  await assert.rejects(ready, { message: 'voice model unavailable: TinyASR 파일이 없습니다: /models/ko.tzf' })
})

test('voice_keeps_the_last_200ms_before_speech_without_repeating_the_previous_turn', async t => {
  const heard: number[][] = [], judged: number[][] = []
  const f = await room(t, {
    detect: async pcm => pcm.length ? [[Number(pcm[0] >= 100), pcm]] : [],
    async end(pcm) { judged.push([...new Set(pcm)]); return true },
    async transcribe(pcm) {
      heard.push([...new Set(pcm)].map(value => value * 10_000 + pcm.filter(byte => byte === value).length))
      return draft('작업 42 확인')
    },
  })
  heard.length = judged.length = 0
  const hear = async (...values: number[]) => {
    for (const value of values) await f.receive({ type: 'frame', generation: 1, userId: 'owner', pcm16: Buffer.alloc(1024, value) })
  }
  const advance = async (ms: number) => { t.mock.timers.tick(ms); await setImmediate() }
  const start = Date.now()
  await hear(1, 2, 3, 4, 5, 6, 7, 8, 9, 100)
  await advance(1000)
  await hear(10, 11, 101, 12)
  await advance(1000)
  await hear(13, 14)
  await f.receive({ type: 'speechEnd', generation: 1, userId: 'owner' })
  await hear(15, 102, 16, 17, 18, 19, 20, 21, 22, 23)
  await advance(300)
  assert.deepEqual(heard, [
    [30_256, 41_024, 51_024, 61_024, 71_024, 81_024, 91_024, 1_001_024],
    [101_024, 111_024, 1_011_024, 121_024],
    [151_024, 1_021_024, 161_024, 171_024, 181_024, 191_024, 201_024, 211_024, 220_256],
  ])
  await advance(700)
  assert.deepEqual(judged, [[100], [101], [102]])
  assert.deepEqual(f.acceptedAt.map(at => at - start), [1000, 2000, 3000])
})

test('voice_superseded_transcription_is_dropped_before_it_starts', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  const started: number[] = [], recorded: number[] = []
  t.mock.method(childProcess, 'spawn', (_: string, args: string[]) => {
    const stdin = new PassThrough(), stdout = new PassThrough(), stderr = new PassThrough(), kind = args.at(-1)
    let busy = Promise.resolve()
    const answer = async (line: string) => {
      const input = Buffer.from(line, 'base64')
      if (kind === 'end') return true
      if (kind === 'vad') {
        const pcm = input.subarray(input.indexOf(10) + 1)
        return pcm.length ? [[Number(pcm.some(Boolean)), pcm.toString('base64')]] : []
      }
      started.push(input.length)
      await new Promise<void>(resolve => setTimeout(resolve, 1500))
      return draft('이어 말한 요청')
    }
    stdin.on('data', data => {
      for (const line of String(data).trim().split('\n'))
        busy = busy.then(async () => { stdout.write(JSON.stringify(await answer(line)) + '\n') })
    })
    return Object.assign(new EventEmitter(), { stdin, stdout, stderr, exitCode: null, kill() { stdout.destroy() } })
  })
  const step = async (ms: number) => {
    for (; ms > 0; ms -= 20) { t.mock.timers.tick(20); for (let i = 0; i < 6; i++) await setImmediate() }
  }
  const local = localModels()
  t.after(local.close)
  const receive = listen('owner', { playing: () => '', speech() {}, record: turn => { recorded.push(turn.asrMs) },
    classify: async () => '작업', accept(_turn, _intent, settle) { settle() }, failed: assert.fail }, prepareModels(local))
  const joined = receive({ type: 'joined', generation: 1 })
  await step(1600)
  await joined
  started.length = 0
  for (let pause = 0; pause < 6; pause++) {
    void receive({ type: 'frame', generation: 1, userId: 'owner', pcm16: Buffer.alloc(640, 12) })
    await step(600)
  }
  await step(6000)
  assert.equal(started.at(-1), 640 * 6)
  assert.ok(started.length < 6, String(started))
  assert.ok(recorded.length === 1 && recorded[0] <= 300 + 2 * 1500, String(recorded))
})

test('voice_model_readiness', async t => {
  const unavailable = async (): Promise<never> => { throw new Error() }
  for (const models of [{ detect: unavailable }, { end: unavailable }, { transcribe: unavailable }]) {
    await t.test(Object.keys(models)[0], async child => {
      const f = await room(child, models)
      await f.say()
      assert.deepEqual(f.output, ['사용 불가'])
      assert.deepEqual(f.external, [])
    })
  }
})

test('voice_early_silence_starts_one_speculation_but_commits_only_the_final_speech', async t => {
  const later = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms))
  const discarded = Promise.withResolvers<string>()
  const frame = { type: 'frame', generation: 1, userId: 'owner', pcm16: Buffer.alloc(640, 12) } as const
  let fragment = false, playing = '', holdDetection: Promise<void> | undefined
  const f = await room(t, {
    playing: () => playing,
    async detect(pcm) {
      if (pcm.some(Boolean)) await holdDetection
      return pcm.length ? [[Number(pcm.some(Boolean)), pcm]] : []
    },
    async transcribe(pcm) {
      if (!pcm.some(Boolean)) return draft('')
      await later(310)
      return draft(fragment && pcm.length === 640 ? '일부분' : '전체 요청')
    },
    async classify(text) {
      if (text === '일부분') return discarded.promise
      await later(350)
      return '상태'
    },
  })
  const step = async (ms: number) => { t.mock.timers.tick(ms); await setImmediate() }
  const start = Date.now()
  await f.receive(frame)
  await step(300); await step(310); await step(350)
  const before = [f.local.length, f.output.length, f.settledAt.length, f.external.length]
  await step(40); await step(310); await step(350)
  assert.deepEqual({ before, accepted: f.acceptedAt.map(at => at - start) }, { before: [0, 0, 0, 1], accepted: [1000] })
  assert.deepEqual([f.local, f.output, f.external], [['owner/전체 요청'], ['전체 요청/상태'], ['전체 요청']])

  fragment = true
  await f.receive(frame)
  await step(300); await step(310)
  assert.deepEqual(f.external, ['전체 요청', '일부분'])
  const next = Date.now()
  await f.receive(frame)
  await step(300); await step(310); await step(350); await step(40)
  assert.deepEqual(f.acceptedAt.slice(1).map(at => at - next), [1000])
  discarded.reject(new Error('discarded'))
  await setImmediate()
  assert.deepEqual([f.local, f.output, f.external, f.settledAt.length],
    [['owner/전체 요청', 'owner/전체 요청'], ['전체 요청/상태', '전체 요청/상태'], ['전체 요청', '일부분', '전체 요청'], 2])

  fragment = false
  await f.receive(frame)
  await step(300); await step(310); await step(350)
  playing = '전체 요청'
  await step(40)
  assert.deepEqual([f.local.length, f.output.length, f.external.length, f.settledAt.length], [2, 2, 4, 3])

  playing = ''
  await f.receive(frame)
  await step(300); await step(310); await step(350); await step(30)
  const delayed = Promise.withResolvers<void>()
  holdDetection = delayed.promise
  const late = f.receive(frame)
  await step(10)
  assert.deepEqual([f.local.length, f.output.length, f.settledAt.length], [2, 2, 3])
  delayed.resolve()
  await late
  await step(290); await step(310); await step(350); await step(40)
  assert.deepEqual([f.local.length, f.output.length, f.external.length, f.settledAt.length], [3, 3, 6, 4])
})

test('voice_speculation_discarded', async t => {
  const decision = Promise.withResolvers<boolean>()
  const classification = Promise.withResolvers<string>()
  const first = Promise.withResolvers<void>()
  let fragment = false
  const f = await room(t, {
    end: async () => fragment ? decision.promise : true,
    transcribe: async pcm => draft(pcm.length === 640 ? '작업' : '작업 42 확인'),
    classify: async text => {
      if (text !== '작업') return '상태'
      first.resolve()
      return classification.promise
    },
  })
  fragment = true
  await f.say()
  await first.promise
  assert.deepEqual(f.output, [])
  fragment = false
  await f.say()
  classification.resolve('실행')
  decision.resolve(true)
  await setImmediate()
  assert.deepEqual(f.output, ['작업 42 확인/상태'])
  assert.deepEqual(f.local, ['owner/작업 42 확인'])
})

test('voice_late_transcription_cannot_cross_a_rejoin', async t => {
  const late = Promise.withResolvers<Transcript>()
  const f = await room(t, { transcribe: async pcm => pcm.some(Boolean) ? late.promise : draft('') })
  await f.say()
  await f.receive({ type: 'left', generation: 1 })
  await f.receive({ type: 'joined', generation: 2 })
  late.resolve(draft('작업 시작'))
  await setImmediate()
  assert.deepEqual([f.local, f.external, f.output], [[], [], []])
})

test('voice_guest_stays_local_and_playback_echo_is_dropped', async t => {
  let playing = ''
  const f = await room(t, { playing: () => playing })
  await f.say('guest')
  await f.say('owner', Buffer.alloc(640))
  playing = '작업 42, 화인'
  await f.say()
  assert.deepEqual(f.local, ['guest/작업 42 확인'])
  assert.deepEqual(f.external, [])
  assert.deepEqual(f.output, [])
})

test('voice_silero_keeps_quiet_speech_and_rejects_loud_noise', async t => {
  const quiet = Buffer.from(new Int16Array(320).fill(20).buffer)
  const f = await room(t, {
    detect: async pcm => pcm.length ? [[pcm.equals(quiet) ? 0.9 : 0.1, pcm]] : [],
  })
  await f.say()
  assert.deepEqual(f.local, [])
  await f.say('owner', quiet)
  assert.deepEqual(f.output, ['작업 42 확인/작업'])
})

test('voice_pause_under_one_second_keeps_the_sentence_together', async t => {
  const f = await room(t, { transcribe: async pcm => draft(pcm.length === 1280 ? '작업 42 확인' : '일부분') })
  await f.receive({ type: 'frame', generation: 1, userId: 'owner', pcm16: Buffer.alloc(640, 12) })
  t.mock.timers.tick(999)
  await setImmediate()
  assert.deepEqual(f.external, ['일부분'])
  assert.deepEqual([f.local, f.output, f.settledAt], [[], [], []])
  await f.say()
  assert.deepEqual(f.output, ['작업 42 확인/작업'])
})

test('voice_silero_tail_keeps_last_packet_deadline', async t => {
  const tail = Buffer.alloc(640, 2)
  const f = await room(t, { detect: async pcm => pcm.length ? [] : [[0.8, tail]] })
  await f.receive({ type: 'frame', generation: 1, userId: 'owner', pcm16: tail })
  t.mock.timers.tick(100)
  await f.receive({ type: 'speechEnd', generation: 1, userId: 'owner' })
  t.mock.timers.tick(899)
  await setImmediate()
  assert.deepEqual(f.output, [])
  t.mock.timers.tick(1)
  await setImmediate()
  assert.deepEqual(f.output, ['작업 42 확인/작업'])
})

test('voice_unfinished_turn_is_not_lost_after_silence', async t => {
  const f = await room(t, { end: async () => false })
  await f.say()
  t.mock.timers.tick(999)
  await setImmediate()
  assert.deepEqual(f.local, [])
  await f.say('guest')
  t.mock.timers.tick(1000)
  await setImmediate()
  assert.deepEqual(f.local.sort(), ['guest/작업 42 확인', 'owner/작업 42 확인'])
  assert.deepEqual(f.external, ['작업 42 확인'])
  assert.deepEqual(f.output, ['작업 42 확인/작업'])
})

test('voice_unfinished_turn_is_classified_while_waiting_and_dropped_when_speech_continues', async t => {
  const f = await room(t, {
    end: async () => false,
    transcribe: async pcm => draft(pcm.length === 1280 ? '다 이어진 요청' : '일부분'),
  })
  await f.say()
  assert.deepEqual(f.external, ['일부분'])
  await f.say()
  assert.deepEqual(f.external, ['일부분', '다 이어진 요청'])
  assert.deepEqual(f.output, [])
  t.mock.timers.tick(2000)
  await setImmediate()
  assert.deepEqual(f.local, ['owner/다 이어진 요청'])
  assert.deepEqual(f.output, ['다 이어진 요청/작업'])
})

test('voice_classification_failure_keeps_local_record', async t => {
  const end = Promise.withResolvers<boolean>()
  let fragment = false
  const f = await room(t, {
    end: async () => fragment ? end.promise : true,
    classify: async () => { throw new Error('429') },
  })
  fragment = true
  await f.say()
  assert.deepEqual(f.output, [])
  end.resolve(true)
  await setImmediate()
  assert.deepEqual(f.local, ['owner/작업 42 확인'])
  assert.deepEqual(f.output, ['사용 불가'])
})

test('voice_committed_turns_stay_separate_and_late_intents_expire', async t => {
  const intent = Promise.withResolvers<string>()
  let text = '처음'
  const f = await room(t, {
    classify: async () => intent.promise,
    transcribe: async pcm => draft(pcm.length > 640 ? '합쳐짐' : text),
  })
  await f.say()
  text = '다음'
  await f.say()
  assert.deepEqual(f.local, ['owner/처음', 'owner/다음'])
  await f.receive({ type: 'left', generation: 1 })
  intent.resolve('작업')
  await setImmediate()
  assert.deepEqual(f.output, [])
})

test('voice_echo_during_a_turn_never_reaches_classification', async t => {
  const one = '빌드가 모두 통과했어', two = '이제 배포만 남아 있어'
  for (const [name, before, during, text] of [
    ['연속 재생', one, two, one + two],
    ['두 번째 문장의 두 글자 에코', one, '“지금 배포 상태를 확인하고 있어”', '지금'],
    ['오인식한 일부', '지금 배포 상태를 확인하고 있어', '', '지금 배포 상대를'],
    ['발화 도중 재생 시작', '', one, '음 ' + one],
  ]) {
    await t.test(name, async child => {
      let playing = before, continued = false
      const f = await room(child, {
        playing: () => playing,
        end: async () => !!before || !!playing || continued,
        transcribe: async () => draft(before || continued ? text : '음'),
      })
      const frame = { type: 'frame', generation: 1, userId: 'owner', pcm16: Buffer.alloc(640, 12) } as const
      if (before) await f.receive(frame)
      else await f.say()
      continued = true
      playing = during
      await f.receive(frame)
      playing = ''
      await f.say()
      child.mock.timers.tick(2000)
      await setImmediate()
      assert.deepEqual([f.local, f.external.includes(text), f.output], [[], false, []])
    })
  }
})

test('voice_stop_inside_a_longer_playback_is_not_echo', async t => {
  const f = await room(t, {
    playing: () => '작업을 멈춰 둘까?',
    transcribe: async () => draft('멈춰'),
    classify: async () => '중단',
  })
  await f.say()
  assert.deepEqual(f.external, ['멈춰'])
  assert.deepEqual(f.output, ['멈춰/중단'])
})

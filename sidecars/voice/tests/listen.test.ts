import assert from 'node:assert/strict'
import { test } from 'node:test'
import { localModels } from '../src/listen_models.ts'
import { mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { setImmediate } from 'node:timers/promises'
import { createListener, type ListenModels, type ListenResult, type ListenConsent } from '../src/listen.ts'

const speech = Buffer.alloc(640)
for (let i = 0; i < speech.length; i += 2) speech.writeInt16LE(7000, i)
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(done => { resolve = done })
  return { promise, resolve }
}
function fixture(models: Partial<ListenModels> = {}) {
  const results: ListenResult<string>[] = []
  const external: string[] = []
  const allowed = new Map<string, ListenConsent>([
    ['owner', { verified: true, local: true, external: true, record: true }],
    ['guest', { verified: true, local: true, external: true, record: true }],
  ])
  let local = 0
  const listener = createListener({
    ownerId: 'owner',
    consent: id => allowed.get(id),
    models: {
      warm: async () => true, complete: async () => true,
      transcribe: async () => { local++; return { text: '상태를 알려줘', confidence: 0.95 } },
      ...models,
    },
    classify: async text => { external.push(text); return text },
    emit: event => results.push(event),
  })
  const frame = (userId = 'owner', pcm16 = speech, generation = 1) =>
    listener.observe({ type: 'frame', userId, generation, pcm16 })
  const end = (userId = 'owner', generation = 1) => listener.observe({ type: 'speechEnd', generation, userId })
  const start = async (generation = 1) => {
    listener.observe({ type: 'joined', generation })
    await setImmediate()
  }
  return { listener, frame, end, start, external, results, allowed, local: () => local }
}

test('voice_model_readiness', async () => {
  for (const models of [
    { warm: async () => false },
    { warm: async () => { throw Error() } },
    { transcribe: async () => { throw Error() } },
  ]) {
    const f = fixture(models)
    await f.start()
    f.frame()
    f.end()
    await setImmediate()
    assert.deepEqual(f.external, [])
    assert.deepEqual(f.results, [])
  }
})

test('voice_speculation_discarded', async () => {
  const endpoint = deferred<boolean>()
  const first = fixture({ complete: () => endpoint.promise })
  await first.start()
  first.frame()
  first.end()
  await setImmediate()
  assert.deepEqual(first.external, ['상태를 알려줘'])
  first.frame()
  endpoint.resolve(true)
  await setImmediate()
  assert.equal(first.results.length, 0)
  first.end()
  await setImmediate()
  assert.equal(first.results.filter(e => e.type === 'request').length, 1)
})

test('voice_guest_local_only_and_unknown_denied', async () => {
  const f = fixture()
  await f.start()
  for (const id of ['guest', 'unknown']) {
    f.frame(id)
    f.end(id)
    await setImmediate()
  }
  assert.equal(f.local(), 1)
  assert.deepEqual(f.external, [])
  assert.deepEqual(f.results.map(e => e.type), ['record'])
  f.allowed.set('owner', { verified: false, local: true, external: true, record: true })
  f.frame()
  f.end()
  await setImmediate()
  assert.deepEqual(f.external, [])
})

test('voice_echo_and_unconfirmed_turn_are_not_requests', async () => {
  const echo = fixture()
  await echo.start()
  echo.listener.playback('상태를 알려 줘.')
  echo.frame()
  echo.listener.playback()
  echo.end()
  await setImmediate()
  assert.deepEqual(echo.external, [])
  assert.deepEqual(echo.results, [])
  const incomplete = fixture({ complete: async () => false })
  await incomplete.start()
  incomplete.frame()
  incomplete.end()
  await setImmediate()
  assert.deepEqual(incomplete.results, [])
})

test('voice_unverified_confidence_reconnect_and_revocation', async () => {
  const low = fixture({ transcribe: async () => ({ text: '상태를 알려줘', confidence: null }) })
  await low.start()
  low.frame()
  low.end()
  await setImmediate()
  assert.deepEqual(low.external, [])
  assert.ok(low.results.some(e => e.type === 'clarify'))
  const late = deferred<{ text: string; confidence: number }>()
  const f = fixture({ transcribe: () => late.promise })
  await f.start()
  f.frame()
  f.end()
  f.allowed.delete('owner')
  f.listener.observe({ type: 'left', generation: 1 })
  await f.start(2)
  late.resolve({ text: '늦은 결과', confidence: 1 })
  await setImmediate()
  f.frame('owner', speech, 1)
  f.end('owner', 1)
  await setImmediate()
  assert.deepEqual(f.external, [])
  assert.deepEqual(f.results, [])
})

test('voice_vad_silence_and_record_consent', async () => {
  const f = fixture()
  await f.start()
  f.frame()
  for (let i = 0; i < 9; i++) f.frame('owner', Buffer.alloc(640))
  await setImmediate()
  assert.equal(f.external.length, 0)
  f.frame('owner', Buffer.alloc(640))
  await setImmediate()
  assert.equal(f.results.filter(e => e.type === 'request').length, 1)
  f.end()
  f.allowed.set('guest', { verified: true, local: true, external: true, record: false })
  f.frame('guest')
  f.end('guest')
  await setImmediate()
  assert.equal(f.results.filter(e => e.userId === 'guest').length, 0)
  assert.equal(f.external.length, 1)
})

test('voice_reconnect_during_classification_never_publishes', async () => {
  const classified = deferred<string>(), results: ListenResult<string>[] = []
  let signal: AbortSignal | undefined
  const listener = createListener({
    ownerId: 'owner', consent: () => ({ verified: true, local: true, external: true, record: true }),
    models: { warm: async () => true, complete: async () => true, transcribe: async () => ({ text: '합성', confidence: 1 }) },
    classify: (_text, abort) => { signal = abort; return classified.promise },
    emit: event => results.push(event),
  })
  listener.observe({ type: 'joined', generation: 1 })
  await setImmediate()
  listener.observe({ type: 'frame', generation: 1, userId: 'owner', pcm16: speech })
  listener.observe({ type: 'speechEnd', generation: 1, userId: 'owner' })
  await setImmediate()
  assert.ok(signal)
  listener.observe({ type: 'reconnecting', generation: 1, attempt: 1 })
  listener.observe({ type: 'joined', generation: 2 })
  assert.ok(signal.aborted)
  classified.resolve('오래된 분류')
  await setImmediate()
  assert.equal(results.length, 0)
})

test('voice_model_process_missing_artifact_and_remote_rejection', async t => {
  const temp = mkdtempDisposableSync(join(tmpdir(), 'listen-'))
  t.after(() => temp.remove())
  const file = join(temp.path, 'smart-turn-v3.2-cpu.onnx')
  assert.throws(() => localModels('python3', file, 'http://192.0.2.1:9/stt'))
  const models = localModels('python3', file, 'http://127.0.0.1:9/stt')
  t.after(() => models.close())
  await assert.rejects(models.warm())
})

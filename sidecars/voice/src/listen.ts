import childProcess from 'node:child_process'
import { createInterface } from 'node:readline'
import type { VoiceEvent } from './events.ts'
import type { SpeechDecision } from './player.ts'

export type Transcript = { text: string; confidence: number | null }
export type Turn = Transcript & { userId: string; generation: number; utterance: number; endMs: number; asrMs: number }
export type Settle = (decision?: SpeechDecision) => void
type Models = ReturnType<typeof localModels>

const startupMs = 60_000, responseMs = 20_000

export class ModelUnavailable extends Error {
  constructor(reason: string) { super(['voice model unavailable', reason].filter(Boolean).join(': ')) }
}

function worker<T>(name: string, limit = 12) {
  const { PATH, VOICE_TRANSCRIBE_MODEL, VOICE_TINYASR, VOICE_SMART_TURN, VOICE_SILERO } = process.env
  const child = childProcess.spawn('python3', ['-u', '-m', 'models.worker', name], {
    cwd: new URL('../', import.meta.url), stdio: ['pipe', 'pipe', 'pipe'],
    env: { PATH, VOICE_TRANSCRIBE_MODEL, VOICE_TINYASR, VOICE_SMART_TURN, VOICE_SILERO, HF_HUB_OFFLINE: '1' },
  })
  type Work = PromiseWithResolvers<T> & { pcm: Buffer; timeoutMs: number }
  const pending: Work[] = []
  let running: Work | undefined, deadline: NodeJS.Timeout, reason = ''
  function close() {
    clearTimeout(deadline)
    child.kill()
    for (const work of [running, ...pending.splice(0)]) work?.reject(new ModelUnavailable(reason))
    running = undefined
  }
  function next() {
    clearTimeout(deadline)
    running = pending.shift()
    if (!running) return
    deadline = setTimeout(close, running.timeoutMs)
    child.stdin.write(running.pcm.toString('base64') + '\n')
  }
  child.on('error', close).on('close', close)
  child.stdin.on('error', () => child.kill())
  createInterface({ input: child.stderr }).on('error', close).on('line', line => { reason = line.replace(/^RuntimeError: /, '') || reason })
  createInterface({ input: child.stdout }).on('error', close).on('line', line => {
    try {
      const value = JSON.parse(line)
      if (value === null) running!.reject(new Error('voice request failed'))
      else { reason = ''; running!.resolve(value) }
      next()
    } catch { close() }
  })
  return {
    close,
    async run(pcm: Buffer, timeoutMs = responseMs, superseded?: AbortSignal) {
      if (child.killed || child.exitCode !== null || pending.length >= limit) throw new ModelUnavailable(reason)
      const work = { ...Promise.withResolvers<T>(), pcm, timeoutMs }
      pending.push(work)
      superseded?.addEventListener('abort', () => {
        const waiting = pending.indexOf(work)
        if (waiting >= 0) pending.splice(waiting, 1)[0].reject(superseded.reason)
      }, { once: true })
      if (!running) next()
      return work.promise
    },
  }
}

export const localTranscribe = () => worker<Transcript>('transcribe')

export function localModels() {
  const turn = worker<boolean>('end')
  const asr = localTranscribe()
  const vad = worker<[number, string][]>('vad', 256)
  return {
    end: turn.run, transcribe: asr.run,
    async detect(pcm: Buffer, userId: string, timeoutMs?: number): Promise<[number, Buffer][]> {
      const frames = await vad.run(Buffer.concat([Buffer.from(userId + '\n'), pcm]), timeoutMs)
      return frames.map(([score, data]) => [score, Buffer.from(data, 'base64')])
    },
    close() { turn.close(); asr.close(); vad.close() },
  }
}

export function prepareModels(local: Models) {
  return { local, ready: warm(local, startupMs) }
}

async function warm(local: Models, timeoutMs?: number) {
  const silence = Buffer.alloc(32000)
  await Promise.all([
    local.end(silence, timeoutMs),
    local.transcribe(silence, timeoutMs),
    local.detect(silence.subarray(0, 1024), '', timeoutMs),
  ])
}

function echo(text: string, history: string[], playing: string) {
  const normalize = (s: string) => s.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
  const a = normalize(text)
  if (a.length < 3) return [...history, playing].some(sentence => normalize(sentence).startsWith(a))
  const b = normalize(history.join('') + (history.at(-1) === playing ? '' : playing))
  return similarSpans(a, b).length > 0
}

export function similarSpans(a: string, b: string, boundaries?: Set<number>) {
  let row = new Array<number>(b.length + 1).fill(0), starts = row.map((_, i) => i)
  if (boundaries) for (let j = 1; j <= b.length; j++) if (!boundaries.has(j)) {
    row[j] = row[j - 1] + 1
    starts[j] = starts[j - 1]
  }
  for (let i = 0; i < a.length; i++) {
    const next = [i + 1], from = [0]
    for (let j = 0; j < b.length; j++) {
      const change = row[j] + Number(a[i] !== b[j]), distance = Math.min(next[j] + 1, row[j + 1] + 1, change)
      next.push(distance)
      from.push(distance === change ? starts[j] : distance === next[j] + 1 ? from[j] : starts[j + 1])
    }
    row = next
    starts = from
  }
  return row.flatMap((distance, end) => distance <= a.length * 0.2 && (!boundaries || boundaries.has(end))
    ? [{ distance, start: starts[end], end }] : [])
}

const pauseMs = 1000, earlyMs = 300, maxSpeechBytes = 960_000, silenceBytes = 32 * 1024, leadBytes = 6400

type Speech = {
  chunks: Buffer[]; bytes: number; voiced: number; playing: string[]; utterance: number
  timer?: NodeJS.Timeout; speculative?: AbortController
  settle?: Settle
}

export function listen<T>(owner: string, hooks: {
  playing(): string
  speech(userId: string, startMs: number): void | Settle
  record(turn: Turn): void
  classify(text: string, turn: Turn, signal: AbortSignal): Promise<T>
  accept(turn: Turn, intent: T, settle: Settle, signal: AbortSignal): void | Promise<void>
  failed(): void
}, prepared: ReturnType<typeof prepareModels>) {
  const active = new Map<string, Speech>(), leads = new Map<string, Buffer>()
  const lastFrame = new Map<string, number>(), detecting = new Map<string, Promise<unknown>>()
  const arrivals = new Map<string, { at: number; bytes: number }[]>()
  let generation = 0, serial = 0
  let models: Models | undefined
  let ready: Promise<unknown>, confirmed = Promise.resolve()

  function reset() {
    for (const s of active.values()) { clearTimeout(s.timer); s.speculative?.abort() }
    confirmed = Promise.resolve()
    active.clear()
    leads.clear()
    lastFrame.clear()
    arrivals.clear()
    detecting.clear()
    models = undefined
  }

  async function pause(userId: string, s: Speech, local: Models, at: number) {
    const utterance = s.utterance = ++serial
    const source = generation, controller = s.speculative = new AbortController()
    const current = () => models === local && source === generation && s.utterance === utterance
    const settle: Settle = decision => { s.settle?.(decision); s.settle = undefined }
    const until = async (ms: number) => {
      const delay = at + ms - Date.now()
      if (delay > 0) await new Promise<void>(resolve => setTimeout(resolve, delay))
    }
    const isOwner = !!owner && userId === owner
    let release: (() => void) | undefined
    try {
      await ready
      if (!current()) return
      if (s.bytes > maxSpeechBytes - silenceBytes) await until(pauseMs)
      if (!current()) return
      const pcm = Buffer.concat(s.chunks.slice(0, s.voiced))
      const ending = s.bytes <= maxSpeechBytes ? local.end(pcm.subarray(s.chunks[0].length), undefined, controller.signal).catch(() => null) : Promise.resolve(null)
      const transcription = s.bytes <= maxSpeechBytes ? local.transcribe(pcm, undefined, controller.signal).then(transcript => {
        if (!current() || !transcript.text.trim()) return
        const turn = { ...transcript, userId, generation: source, utterance, endMs: at, asrMs: Date.now() - at }
        const playing = hooks.playing()
        const intent = isOwner && !echo(turn.text, s.playing, playing)
          ? Promise.resolve().then(() => current() ? hooks.classify(turn.text, turn, controller.signal) : null).catch(() => null) : undefined
        return { turn, intent, playing }
      }).catch(() => null) : Promise.resolve(null)
      const [ended] = await Promise.all([ending, until(pauseMs)])
      if (!current()) return
      if (ended === false) await new Promise<void>(resolve => setTimeout(resolve, pauseMs))
      await detecting.get(userId)
      if (!current()) return
      active.delete(userId)
      const playing = hooks.playing(), previous = confirmed
      if (isOwner) confirmed = new Promise<void>(resolve => { release = resolve })
      const result = await transcription
      if (!current()) return
      const failed = ended === null || result === null || s.bytes > maxSpeechBytes
      if (result?.playing && result.playing !== s.playing.at(-1)) s.playing.push(result.playing)
      const audible = result && !echo(result.turn.text, s.playing, playing)
      if (!failed && audible) hooks.record(result.turn)
      else controller.abort()
      if (isOwner) await previous
      if (!current()) return
      if (failed) { settle(result ? 'aside' : 'cough'); return hooks.failed() }
      if (!audible || !result.intent) return settle(result ? 'echo' : 'cough')
      const intent = await result.intent
      if (!current()) return
      if (intent !== null) return await hooks.accept(result.turn, intent, settle, controller.signal)
      settle('aside')
      hooks.failed()
    } catch {
      await until(pauseMs)
      if (!current()) return
      if (active.get(userId) === s) active.delete(userId)
      s.utterance = 0
      settle('cough')
      hooks.failed()
    } finally { controller.abort(); release?.() }
  }

  return async (event: VoiceEvent) => {
    if (event.type === 'joined' && event.generation > generation) {
      reset()
      generation = event.generation
      const local = models = prepared.local
      try {
        ready = generation === 1 ? prepared.ready : Promise.all([local.detect(Buffer.alloc(0), owner), warm(local)])
        await ready
      } catch {
        if (generation === event.generation && models === local) {
          reset()
          hooks.failed()
          return false
        }
      }
      return
    }
    if (event.generation !== generation || !models) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) return reset()
    if (event.type !== 'frame' && event.type !== 'speechEnd') return
    const local = models, playing = hooks.playing(), { userId } = event
    const at = event.type === 'frame' ? Date.now() : lastFrame.get(userId) ?? Date.now()
    const received = arrivals.get(userId) ?? []
    arrivals.set(userId, received)
    if (event.type === 'frame') { lastFrame.set(userId, at); received.push({ at, bytes: event.pcm16.length }) }
    else lastFrame.delete(userId)
    const detected = Promise.withResolvers<void>()
    const through = Promise.all([detecting.get(userId), detected.promise])
    detecting.set(userId, through)
    void through.then(() => { if (detecting.get(userId) === through) detecting.delete(userId) })
    try {
      const frames = await local.detect(event.type === 'frame' ? event.pcm16 : Buffer.alloc(0), userId)
      if (models !== local || event.generation !== generation) return
      for (const [score, pcm] of frames) {
        append(local, userId, pcm, score >= 0.5, playing, at, received[0]?.at ?? at)
        for (let left = pcm.length; left > 0 && received.length;) {
          const used = Math.min(left, received[0].bytes)
          left -= used
          if (!(received[0].bytes -= used)) received.shift()
        }
      }
      if (event.type === 'speechEnd') leads.delete(userId)
    } catch (error) {
      if (models !== local) return
      reset()
      throw error
    } finally { detected.resolve() }
  }

  function append(local: Models, userId: string, pcm16: Buffer, voiced: boolean, playing: string, at: number, startMs: number) {
    const lead = leads.get(userId) ?? Buffer.alloc(0)
    if (voiced) leads.delete(userId)
    else leads.set(userId, Buffer.concat([lead, pcm16]).subarray(-leadBytes))
    let s = active.get(userId)
    if (!s && !voiced) return
    s ??= { chunks: [lead], bytes: lead.length, voiced: 0, playing: [], utterance: 0 }
    active.set(userId, s)
    if (playing && playing !== s.playing.at(-1)) s.playing.push(playing)
    if (voiced) s.settle ??= hooks.speech(userId, startMs) || undefined
    if (!voiced && (s.chunks.length - s.voiced) * 32 >= pauseMs) return
    s.bytes += pcm16.length
    if (s.bytes <= maxSpeechBytes) s.chunks.push(pcm16)
    if (!voiced) return
    s.voiced = s.chunks.length
    s.utterance = 0
    s.speculative?.abort()
    clearTimeout(s.timer)
    s.timer = setTimeout(pause, Math.max(0, at + earlyMs - Date.now()), userId, s, local, at)
  }
}

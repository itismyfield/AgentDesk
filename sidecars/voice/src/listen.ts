import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import type { VoiceEvent } from './events.ts'

export type Transcript = { text: string; confidence: number | null }
type Turn = Transcript & { userId: string; generation: number; utterance: number }
type Models = {
  end(pcm: Buffer): Promise<boolean>
  transcribe(pcm: Buffer): Promise<Transcript>
  close(): void
}

function worker<T>(name: string) {
  const { PATH, VOICE_TRANSCRIBE_URL, VOICE_SMART_TURN } = process.env
  const child = spawn('python3', ['-u', '-m', 'models.worker', name], {
    cwd: new URL('../', import.meta.url), stdio: ['pipe', 'pipe', 'ignore'],
    env: { PATH, VOICE_TRANSCRIBE_URL, VOICE_SMART_TURN, HF_HUB_OFFLINE: '1' },
  })
  const pending: PromiseWithResolvers<T>[] = []
  let closed = false
  function close() {
    if (closed) return
    closed = true
    child.kill()
    for (const job of pending.splice(0)) job.reject(new Error('voice model unavailable'))
  }
  child.on('error', close).on('close', close)
  child.stdin.on('error', close)
  createInterface({ input: child.stdout }).on('error', close).on('line', line => {
    try {
      const value = JSON.parse(line)
      pending.shift()!.resolve(value)
    } catch { close() }
  })
  return {
    close,
    async run(pcm: Buffer) {
      if (closed || pending.length >= 12) throw new Error('voice model unavailable')
      const job = Promise.withResolvers<T>()
      pending.push(job)
      const timeout = setTimeout(close, 20_000)
      child.stdin.write(pcm.toString('base64') + '\n')
      return job.promise.finally(() => clearTimeout(timeout))
    },
  }
}

function localModels(): Models {
  const turn = worker<boolean>('end')
  const asr = worker<Transcript>('transcribe')
  return {
    end: turn.run, transcribe: asr.run,
    close() { turn.close(); asr.close() },
  }
}

function echo(text: string, playing: string) {
  const normalize = (s: string) => s.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
  const a = normalize(text), b = normalize(playing)
  if (b.includes(a)) return true
  if (!b) return false
  let row = Array.from({ length: b.length + 1 }, (_, i) => i)
  for (let i = 0; i < a.length; i++) {
    const next = [i + 1]
    for (let j = 0; j < b.length; j++)
      next.push(Math.min(next[j] + 1, row[j + 1] + 1, row[j] + Number(a[i] !== b[j])))
    row = next
  }
  return row[b.length] <= Math.max(a.length, b.length) * 0.2
}

type Speech = {
  chunks: Buffer[]; bytes: number; voiced: number; playing: string; utterance: number
  timer?: NodeJS.Timeout
}

export function listen<T>(owner: string, hooks: {
  playing(): string
  speech(userId: string): void
  record(turn: Turn): void
  classify(text: string): Promise<T>
  accept(turn: Turn, intent: T): void
  clarify(turn: Turn): void
  failed(): void
}, open: () => Models = localModels) {
  const active = new Map<string, Speech>()
  let generation = 0, serial = 0
  let models: Models | undefined
  let ready: Promise<unknown>

  function reset() {
    for (const s of active.values()) clearTimeout(s.timer)
    active.clear()
    models?.close()
    models = undefined
  }

  async function pause(userId: string, s: Speech, local: Models) {
    const utterance = s.utterance = ++serial
    const current = () => active.get(userId)?.utterance === utterance
    try {
      await ready
      if (!current()) return
      if (s.bytes > 960_000) {
        active.delete(userId)
        return
      }
      const pcm = Buffer.concat(s.chunks.slice(0, s.voiced))
      const isOwner = !!owner && userId === owner
      const [complete, result] = await Promise.all([
        local.end(pcm).then(ended => {
          if (!ended && current()) {
            s.utterance = 0
            s.timer = setTimeout(() => active.delete(userId), 2000)
          }
          return ended
        }),
        local.transcribe(pcm).then(async transcript => {
          if (!current() || echo(transcript.text, s.playing) || echo(transcript.text, hooks.playing())) return
          const turn = { ...transcript, userId, generation, utterance }
          const confident = turn.confidence !== null && turn.confidence >= 0.8
          const intent = isOwner && confident ? await hooks.classify(turn.text) : undefined
          return { turn, intent }
        }),
      ])
      if (!current() || !complete) return
      active.delete(userId)
      if (!result) return
      hooks.record(result.turn)
      if (!isOwner) return
      if (result.intent === undefined) hooks.clarify(result.turn)
      else hooks.accept(result.turn, result.intent)
    } catch {
      if (current()) {
        active.delete(userId)
        hooks.failed()
      }
    }
  }

  return async (event: VoiceEvent) => {
    if (event.type === 'joined' && event.generation > generation) {
      reset()
      generation = event.generation
      let local: Models | undefined
      try {
        local = models = open()
        const silence = Buffer.alloc(32000)
        ready = Promise.all([local.end(silence), local.transcribe(silence)])
        await ready
      } catch {
        if (generation === event.generation && models === local) {
          reset()
          hooks.failed()
        }
      }
      return
    }
    if (event.generation !== generation || !models) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) return reset()
    if (event.type !== 'frame') return
    const { userId, pcm16 } = event
    let energy = 0
    for (let i = 0; i + 1 < pcm16.length; i += 2) energy += pcm16.readInt16LE(i) ** 2
    const voiced = energy > 300 ** 2 * pcm16.length / 2
    let s = active.get(userId)
    if (!s) {
      if (!voiced) return
      s = { chunks: [], bytes: 0, voiced: 0, playing: hooks.playing(), utterance: 0 }
      active.set(userId, s)
      hooks.speech(userId)
    }
    if (!voiced && s.chunks.length - s.voiced >= 15) return
    s.bytes += pcm16.length
    if (s.bytes <= 960_000) s.chunks.push(pcm16)
    if (!voiced) return
    s.voiced = s.chunks.length
    s.utterance = 0
    clearTimeout(s.timer)
    s.timer = setTimeout(pause, 300, userId, s, models)
  }
}

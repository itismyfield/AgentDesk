import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import type { VoiceEvent } from './events.ts'

export type Transcript = { text: string; confidence: number | null }
export type Turn = Transcript & { userId: string; generation: number; utterance: number }
type Models = ReturnType<typeof localModels>

function worker<T>(name: string, limit = 12) {
  const { PATH, VOICE_TRANSCRIBE_MODEL, VOICE_SMART_TURN, VOICE_SILERO } = process.env
  const child = spawn('python3', ['-u', '-m', 'models.worker', name], {
    cwd: new URL('../', import.meta.url), stdio: ['pipe', 'pipe', 'ignore'],
    env: { PATH, VOICE_TRANSCRIBE_MODEL, VOICE_SMART_TURN, VOICE_SILERO, HF_HUB_OFFLINE: '1' },
  })
  const pending: PromiseWithResolvers<T>[] = []
  let deadline: NodeJS.Timeout
  function close() {
    clearTimeout(deadline)
    child.kill()
    for (const job of pending.splice(0)) job.reject(new Error('voice model unavailable'))
  }
  child.on('error', close).on('close', close)
  child.stdin.on('error', close)
  createInterface({ input: child.stdout }).on('error', close).on('line', line => {
    try {
      const value = JSON.parse(line)
      const job = pending.shift()!
      if (value === null) job.reject(new Error('voice request failed'))
      else job.resolve(value)
      if (pending.length) deadline.refresh()
      else clearTimeout(deadline)
    } catch { close() }
  })
  return {
    close,
    async run(pcm: Buffer) {
      if (child.killed || child.exitCode !== null || pending.length >= limit) throw new Error('voice model unavailable')
      const job = Promise.withResolvers<T>()
      if (pending.push(job) === 1) deadline = setTimeout(close, 20_000)
      child.stdin.write(pcm.toString('base64') + '\n')
      return job.promise
    },
  }
}

function localModels() {
  const turn = worker<boolean>('end')
  const asr = worker<Transcript>('transcribe')
  const vad = worker<[number, string][]>('vad', 256)
  return {
    end: turn.run, transcribe: asr.run,
    async detect(pcm: Buffer, userId: string): Promise<[number, Buffer][]> {
      const frames = await vad.run(Buffer.concat([Buffer.from(userId + '\n'), pcm]))
      return frames.map(([score, data]) => [score, Buffer.from(data, 'base64')])
    },
    close() { turn.close(); asr.close(); vad.close() },
  }
}

function echo(text: string, history: string[], playing: string) {
  const normalize = (s: string) => s.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
  const a = normalize(text)
  if (a.length < 3) return [...history, playing].some(sentence => normalize(sentence).startsWith(a))
  const b = normalize(history.join('') + (history.at(-1) === playing ? '' : playing))
  let row = new Array<number>(b.length + 1).fill(0)
  for (let i = 0; i < a.length; i++) {
    const next = [i + 1]
    for (let j = 0; j < b.length; j++)
      next.push(Math.min(next[j] + 1, row[j + 1] + 1, row[j] + Number(a[i] !== b[j])))
    row = next
  }
  return row.some(distance => distance <= a.length * 0.2)
}

const pauseMs = 1000

type Speech = {
  chunks: Buffer[]; bytes: number; voiced: number; playing: string[]; utterance: number
  timer?: NodeJS.Timeout
  resolveSpeech?: (text?: string) => void
}

export function listen<T>(owner: string, hooks: {
  playing(): string
  speech(userId: string): void | ((text?: string) => void)
  record(turn: Turn): void
  classify(text: string, turn: Turn): Promise<T>
  accept(turn: Turn, intent: T): void
  clarify(turn: Turn): void
  failed(): void
}, open: () => Models = localModels) {
  const active = new Map<string, Speech>()
  const lastFrame = new Map<string, number>()
  let generation = 0, serial = 0
  let models: Models | undefined
  let ready: Promise<unknown>

  function reset() {
    for (const s of active.values()) clearTimeout(s.timer)
    active.clear()
    lastFrame.clear()
    models?.close()
    models = undefined
  }

  async function classify(turn: Turn) {
    try { return await hooks.classify(turn.text, turn) } catch { return null }
  }

  async function pause(userId: string, s: Speech, local: Models) {
    const utterance = s.utterance = ++serial
    const source = generation
    const current = () => models === local && source === generation && s.utterance === utterance
    try {
      await ready
      if (!current()) return
      if (s.bytes > 960_000) throw new Error('speech too long')
      const pcm = Buffer.concat(s.chunks.slice(0, s.voiced))
      const isOwner = !!owner && userId === owner
      let incomplete = false
      const [, result] = await Promise.all([
        local.end(pcm).then(async ended => {
          incomplete = !ended
          if (incomplete && current()) await new Promise<void>(resolve => { s.timer = setTimeout(resolve, 2000) })
          if (current()) active.delete(userId)
        }),
        local.transcribe(pcm).then(transcript => {
          if (!current() || echo(transcript.text, s.playing, hooks.playing())) return
          const turn = { ...transcript, userId, generation, utterance }
          const intent = isOwner && !incomplete && (turn.confidence === null || turn.confidence >= 0.8) ? classify(turn) : undefined
          return { turn, intent }
        }),
      ])
      if (!current()) return
      s.resolveSpeech?.(result?.turn.text)
      if (!result) return
      hooks.record(result.turn)
      if (!isOwner) return
      if (!result.intent && result.turn.confidence !== null && !(result.turn.confidence >= 0.8)) return hooks.clarify(result.turn)
      const intent = await (result.intent ?? classify(result.turn))
      if (!current()) return
      if (intent === null) return hooks.failed()
      hooks.accept(result.turn, intent)
    } catch {
      if (!current()) return
      if (active.get(userId) === s) active.delete(userId)
      s.utterance = 0
      s.resolveSpeech?.()
      hooks.failed()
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
        ready = Promise.all([local.end(silence), local.transcribe(silence), local.detect(silence.subarray(0, 1024), '')])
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
    if (event.type === 'frame') lastFrame.set(userId, at)
    else lastFrame.delete(userId)
    try {
      const frames = await local.detect(event.type === 'frame' ? event.pcm16 : Buffer.alloc(0), userId)
      if (models !== local || event.generation !== generation) return
      for (const [score, pcm] of frames) append(local, userId, pcm, score >= 0.5, playing, at)
    } catch (error) {
      if (models !== local) return
      reset()
      throw error
    }
  }

  function append(local: Models, userId: string, pcm16: Buffer, voiced: boolean, playing: string, at: number) {
    let s = active.get(userId)
    if (!s && !voiced) return
    s ??= { chunks: [], bytes: 0, voiced: 0, playing: [], utterance: 0 }
    active.set(userId, s)
    if (playing && playing !== s.playing.at(-1)) s.playing.push(playing)
    if (voiced && (!s.bytes || s.utterance)) s.resolveSpeech = hooks.speech(userId) || undefined
    if (!voiced && (s.chunks.length - s.voiced) * 32 >= pauseMs) return
    s.bytes += pcm16.length
    if (s.bytes <= 960_000) s.chunks.push(pcm16)
    if (!voiced) return
    s.voiced = s.chunks.length
    s.utterance = 0
    clearTimeout(s.timer)
    s.timer = setTimeout(pause, Math.max(0, at + pauseMs - Date.now()), userId, s, local)
  }
}

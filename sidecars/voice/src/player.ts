import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type FillerGroup } from './fillers.ts'
import { ttsSampleRate } from './model_config.ts'
import type { ClipPart, SpokenClip } from './tts.ts'
export const cutMark = ' (말하다가 끊김)'
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough' | 'aside' | 'echo'
const reasons = { continued: 'speech', stop: 'speech', aside: 'speech', backchannel: 'backchannel', cough: 'sound', echo: 'echo' } as const
export type Pause = { startMs: number; stopMs: number; reason: typeof reasons[SpeechDecision] | null; pausedMs: number; resumedMs: number | null }
export type Purpose = 'answer' | 'receipt' | 'notice' | 'failure'
type Source = { kind?: string; refs?: string[]; title?: string; purpose?: Purpose; answerRefs?: string[] }
type Heard = (text: string, kind: string, refs?: string[], title?: string, unfinished?: string) => void
const sentences = new Intl.Segmenter('ko', { granularity: 'sentence' })
export type PlayedClip = { at_ms: number; kind: ClipPart; resumed: boolean }
type Playback = { transmission?: 'playing' | 'paused' }
type Batch = Playback & { bytes: number; complete: boolean }
interface Clip extends SpokenClip, Source, Playback { userId: string; offset: number; start?: number; batch?: Batch; filler?: boolean; onFirstFrame?(): void; reply?: number; done?: boolean }

function spokenPrefix({ text, pcm16, offset, start = 0, batch }: Clip) {
  text = text.trim()
  const bytes = batch?.bytes ?? pcm16.length
  const index = batch && !batch.complete ? 0 : Math.ceil((start + offset) * text.length / bytes) - 1
  const sentence = sentences.segment(text).containing(index)
  return sentence && { text: text.slice(0, sentence.index + sentence.segment.length).trimEnd(), unfinished: text.slice(sentence.index) }
}

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 4000, heard?: Heard,
  first?: (kind: string, refs: string[], purpose: Purpose, answerRefs: string[]) => void, events: { paused?: Heard; used?: string[]; cancelled?(refs: string[]): void; settled?(pause: Pause): void; clip?(entry: PlayedClip): void } = {}) {
  const pick = fillerCycle(cached, events.used)
  const pending = new Set<number>()
  const replies = new Map<number, { cut: AbortController; meta: Source; batch?: Batch }>()
  let waiting: { id: number; timer: NodeJS.Timeout } | undefined
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let serial = 0, speaking: number | undefined, audible: number | undefined
  let active: Clip | undefined
  let last: Clip | undefined
  let paused: Clip | undefined
  let partial: Clip | undefined
  let base = 0
  let held: { id: number; clip: Clip; startMs: number; stopMs: number; pausedMs: number; decision?: SpeechDecision } | undefined

  const current = () => active ?? paused ?? (speaking === undefined ? undefined : last)

  function holdFiller(id?: number) {
    if (id !== undefined && id !== waiting?.id) return false
    clearTimeout(waiting?.timer)
    queue.splice(0, Infinity, ...queue.filter(clip => !clip.filler))
    return true
  }

  function stopFiller(id?: number) {
    if (!holdFiller(id)) return
    waiting = undefined
    if ((active ?? paused)?.filler) silence()
  }

  function publish(state: 'paused' | 'interrupted' | 'finished') {
    if (!partial) return
    const clip = partial
    const kind = clip.filler ? 'filler' : clip.kind ?? 'reply'
    const { text, unfinished } = state === 'finished' ? { text: clip.text } : spokenPrefix(clip) ?? {}
    if (state === 'paused') {
      if (text) events.paused?.(text, kind, clip.refs, clip.title)
      return
    }
    partial = undefined
    if (text) heard?.(state === 'interrupted' ? text + cutMark : text, kind, clip.refs, clip.title, unfinished)
  }

  function silence() {
    publish(active && active.stream !== 'chunk' && active.offset === active.pcm16.length ? 'finished' : 'interrupted')
    const stop = active || paused || speaking !== undefined
    active = paused = speaking = undefined
    if (stop) call.stopPlayback()
    if (held?.decision) settlePause(null)
  }

  function drop(reply: number) {
    const dropped = replies.get(reply), next = paused?.reply === reply ? paused : queue.find(clip => clip.reply === reply)
    const between = !partial && audible === reply
    stopFiller(reply)
    replies.delete(reply)
    dropped?.cut.abort()
    if (dropped?.meta.purpose === 'answer') events.cancelled?.(dropped.meta.answerRefs ?? dropped.meta.refs ?? [])
    queue.splice(0, Infinity, ...queue.filter(clip => clip.reply !== reply))
    if (current()?.reply !== reply) return
    if (between && !next?.done && (current()?.kind === 'reply' || current()?.kind === 'result'))
      heard?.('(말하다가 끊김)', 'interrupted')
    silence()
  }

  function discard() {
    for (const reply of replies.keys()) drop(reply)
    silence()
    queue.length = 0
  }

  function finish(clip: Clip) {
    if (clip.stream === 'chunk' || clip.offset !== clip.pcm16.length) return
    publish('finished')
  }

  const position = (clip: Clip, offset = clip.offset) => Math.round(((clip.start ?? 0) + offset) * 1000 / (ttsSampleRate * 2))

  function settlePause(resumedMs: number | null) {
    if (!held) return
    const { startMs, stopMs, pausedMs, decision } = held
    held = undefined
    events.settled?.({ startMs, stopMs, reason: decision ? reasons[decision] : null, pausedMs, resumedMs })
  }

  function pump() {
    if (generation === undefined || active || pending.size) return
    const index = speaking === undefined ? 0 : queue.findIndex(clip => clip.reply === speaking)
    const clip = paused ?? (index < 0 ? undefined : queue.splice(index, 1)[0])
    paused = undefined
    if (!clip) return
    if (clip.filler && !clip.offset) {
      const pcm = cached(clip.text)
      if (!pcm) return pump()
      clip.pcm16 = pcm
    }
    if (!clip.filler) speaking = clip.reply
    if (clip.done) { replies.delete(speaking!); silence(); return pump() }
    base = clip.offset
    last = active = clip
    if (!call.play({ generation, userId: clip.userId, pcm16: clip.pcm16.subarray(base), stream: clip.stream })) {
      discard()
    }
  }

  function observe(event: VoiceEvent, startMs = Date.now()): number | undefined {
    if (event.type === 'joined') {
      if (event.generation <= lastGeneration) return
      discard(); pending.clear(); generation = lastGeneration = event.generation
      return
    }
    if (generation === undefined || generation !== event.generation) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) {
      discard(); pending.clear()
      settlePause(null)
      generation = undefined
    } else if (event.type === 'speechStart') {
      const id = ++serial
      pending.add(id)
      const playing = current(), batch = playing?.batch ?? playing
      if (batch?.transmission === 'playing') batch.transmission = 'paused'
      if (active && active.offset === active.pcm16.length) finish(active)
      else paused = active ?? paused
      const cut = active === paused && active && position(active) ? active : undefined
      active = undefined
      call.stopPlayback()
      if (cut) held ??= { id, clip: cut, startMs, stopMs: Date.now() - startMs, pausedMs: position(cut) }
      publish('paused')
      return id
    } else if (event.type === 'playbackProgress' && active?.userId === event.userId) {
      if (Number.isSafeInteger(event.acceptedBytes) && event.acceptedBytes % 2 === 0
        && event.acceptedBytes >= active.offset - base && event.acceptedBytes <= active.pcm16.length - base) {
        const batch = active.batch ?? active
        if (event.acceptedBytes > active.offset - base && batch.transmission !== 'playing') {
          events.clip?.({ at_ms: Date.now(), kind: active.part ?? 'whole', resumed: batch.transmission === 'paused' })
          batch.transmission = 'playing'
        }
        if (!active.offset && event.acceptedBytes > 0) {
          active.onFirstFrame?.()
          if (!active.filler) first?.(active.kind ?? 'reply', active.refs ?? [], active.purpose ?? 'notice', active.answerRefs ?? active.refs ?? [])
        }
        if (event.acceptedBytes && held?.clip === active) settlePause(position(active, base))
        active.offset = base + event.acceptedBytes
        if (active.offset) partial = active
        if (active.offset && !active.filler) audible = active.reply
      }
    } else if (event.type === 'playbackStopped' && active?.userId === event.userId) {
      const clip = active
      finish(clip)
      if (event.reason !== 'finished') return void discard()
      if (clip.offset !== clip.pcm16.length) {
        if (clip.reply === undefined) silence()
        else drop(clip.reply)
      }
      active = undefined
      pump()
    }
  }

  function say(clip: SpokenClip, source: number, userId: string, reply?: number, done = false) {
    if (source !== generation || (!clip.pcm16.length && clip.stream !== 'end' && !done) || clip.pcm16.length % 2) return
    if (reply !== undefined) stopFiller(reply)
    const stream = reply !== undefined && !done ? replies.get(reply) : undefined
    const batch = stream?.batch ?? { bytes: 0, complete: false }
    const start = batch.bytes
    batch.bytes += clip.pcm16.length
    batch.complete = clip.stream !== 'chunk'
    if (stream) stream.batch = batch.complete ? undefined : batch
    queue.push({ ...clip, userId, offset: 0, start, batch, reply, done })
    pump()
  }

  return {
    observe, say,
    stream(source: number, userId: string, meta: Source = {}, fill?: { group: FillerGroup; endMs: number }) {
      const id = ++serial, cut = new AbortController(), { signal } = cut
      let closed = false
      const purpose = meta.purpose ?? (meta.kind === 'reply' || meta.kind === 'result' ? 'answer' : 'notice')
      meta = { ...meta, purpose }
      replies.set(id, { cut, meta })
      if (source !== generation) drop(id)
      if (fill && source === generation) {
        stopFiller()
        const timer = setTimeout(() => {
          const clip = current() || queue.length ? undefined : pick(fill.group)
          if (!clip) return
          queue.push({ ...clip, part: 'phrase', refs: meta.refs, userId, offset: 0, reply: id })
          pump()
        }, Math.max(0, delayMs - (Date.now() - fill.endMs)))
        waiting = { id, timer }
      }
      const enqueue = (clip: SpokenClip, done = false) => { if (!closed && !signal.aborted) say({ ...clip, ...meta }, source, userId, id, done) }
      return Object.assign((clip: SpokenClip) => enqueue(clip), {
        signal, purpose, refs: meta.answerRefs ?? meta.refs ?? [], texted: () => { holdFiller(id) }, cut: () => { drop(id); pump() },
        close() { enqueue({ text: '', pcm16: Buffer.alloc(0) }, true); closed = true },
      })
    },
    playing: () => current()?.text ?? '',
    idle: () => !pending.size && !current() && !queue.length,
    speechDecision(source: number, id: number, decision: SpeechDecision) {
      if (source !== generation || !pending.delete(id)) return
      if (held?.id === id) held.decision = decision
      if (decision === 'stop') discard()
      else if (decision === 'continued') {
        stopFiller()
        if (audible !== undefined) drop(audible)
      }
      pump()
      if (held?.decision && held.clip !== active && held.clip !== paused) settlePause(null)
    },
    echoCandidate(text: string) {
      const clip = current()
      const normalize = (value: string) => value.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
      const probe = normalize(text)
      if (!clip || probe.length < 8) return false
      const source = normalize(clip.text)
      if (source.includes(probe)) return true
      if (source.length !== probe.length) return false
      return [...probe].filter((char, i) => char !== source[i]).length <= Math.floor(probe.length * 0.05)
    },
  }
}

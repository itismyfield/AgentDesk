import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type FillerGroup } from './fillers.ts'
import type { SpokenClip } from './tts.ts'
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough'
type Source = { kind?: string; refs?: string[] }
type Heard = (text: string, kind: string, refs?: string[]) => void
const sentences = new Intl.Segmenter('ko', { granularity: 'sentence' })
type Batch = { bytes: number; complete: boolean }
interface Clip extends SpokenClip, Source { userId: string; offset: number; start?: number; batch?: Batch; filler?: FillerGroup; onFirstFrame?(): void; reply?: number; done?: boolean }

function spokenPrefix({ text, pcm16, offset, start = 0, batch }: Clip) {
  text = text.trim()
  const bytes = batch?.bytes ?? pcm16.length
  const index = batch && !batch.complete ? 0 : Math.ceil((start + offset) * text.length / bytes) - 1
  const sentence = sentences.segment(text).containing(index)
  return sentence && text.slice(0, sentence.index + sentence.segment.length).trimEnd()
}

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 1500, heard?: Heard,
  first?: (kind: string, refs: string[]) => void, events: { paused?: Heard; noticeDropped?(reason: string): void } = {}) {
  const pick = fillerCycle(cached)
  const pending = new Set<number>()
  const replies = new Map<number, { cut: AbortController; kind?: string; batch?: Batch }>()
  let waiting: { id: number; userId: string; refs?: string[]; late: number; follow: FillerGroup; timer?: NodeJS.Timeout } | undefined
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let serial = 0, speaking: number | undefined, audible: number | undefined
  let active: Clip | undefined
  let last: Clip | undefined
  let paused: Clip | undefined
  let partial: Clip | undefined
  let base = 0

  const current = () => active ?? paused ?? (speaking === undefined ? undefined : last)

  function stopFiller(id?: number) {
    if (id !== undefined && id !== waiting?.id) return
    clearTimeout(waiting?.timer)
    waiting = undefined
    queue.splice(0, Infinity, ...queue.filter(clip => !clip.filler))
    const clip = active ?? paused
    if (clip?.filler && (id === undefined || (!clip.offset && clip.filler !== 'work'))) silence()
  }

  function publish(state: 'paused' | 'interrupted' | 'finished') {
    if (!partial) return
    const clip = partial
    const kind = clip.filler && clip.filler !== 'work' ? 'filler' : clip.filler ?? clip.kind ?? 'reply'
    const text = state === 'finished' ? clip.text : spokenPrefix(clip)
    if (state === 'paused') {
      if (text) events.paused?.(text, kind, clip.refs)
      return
    }
    partial = undefined
    if (text) heard?.(state === 'interrupted' ? text + ' (말하다가 끊김)' : text, kind, clip.refs)
  }

  function silence() {
    publish(active && active.stream !== 'chunk' && active.offset === active.pcm16.length ? 'finished' : 'interrupted')
    const stop = active || paused || speaking !== undefined
    active = paused = speaking = undefined
    if (stop) call.stopPlayback()
  }

  function drop(reply: number, reason = 'speech') {
    const dropped = replies.get(reply), next = paused?.reply === reply ? paused : queue.find(clip => clip.reply === reply)
    const between = !partial && audible === reply
    if ((dropped?.kind === 'intro' || dropped?.kind === 'arrival') && !(between && next?.done)) {
      const state = audible === reply ? 'audible' : pending.size ? 'pending' : current()?.reply === reply ? 'playing' : 'queued'
      events.noticeDropped?.([dropped.kind, state, reason].join(':'))
    }
    stopFiller(reply)
    replies.delete(reply)
    dropped?.cut.abort()
    queue.splice(0, Infinity, ...queue.filter(clip => clip.reply !== reply))
    if (current()?.reply !== reply) return
    if (between && !next?.done && (current()?.kind === 'reply' || current()?.kind === 'result'))
      heard?.('(말하다가 끊김)', 'interrupted')
    silence()
  }

  function discard(reason: string) {
    for (const reply of replies.keys()) drop(reply, reason)
    silence()
    queue.length = 0
  }

  function schedule(id: number) {
    if (waiting?.id !== id || waiting.timer || waiting.late >= 2) return
    waiting.timer = setTimeout(() => {
      if (waiting?.id !== id) return
      waiting.timer = undefined
      waiting.late++
      filler(waiting.follow, id)
    }, waiting.late === 0 ? delayMs : 8000)
  }

  function finish(clip: Clip) {
    if (clip.stream === 'chunk' || clip.offset !== clip.pcm16.length) return
    publish('finished')
    if (clip.filler) schedule(clip.reply!)
  }

  function pump() {
    if (generation === undefined || active || pending.size) return
    const index = speaking === undefined ? 0 : queue.findIndex(clip => clip.reply === speaking)
    const clip = paused ?? (index < 0 ? undefined : queue.splice(index, 1)[0])
    paused = undefined
    if (!clip) return
    if (clip.filler && !clip.offset) {
      const pcm = cached(clip.text)
      if (!pcm) { schedule(clip.reply!); return pump() }
      clip.pcm16 = pcm
    }
    if (!clip.filler) speaking = clip.reply
    if (clip.done) { replies.delete(speaking!); silence(); return pump() }
    base = clip.offset
    last = active = clip
    if (!call.play({ generation, userId: clip.userId, pcm16: clip.pcm16.subarray(base), stream: clip.stream })) {
      discard('play-rejected')
    }
  }

  function filler(group: FillerGroup, id: number) {
    if (waiting?.id !== id) return
    const clip = pick(group)
    if (clip) {
      queue.push({ ...clip, refs: waiting.refs, userId: waiting.userId, offset: 0, reply: id })
      pump()
    } else schedule(id)
  }

  function observe(event: VoiceEvent): number | undefined {
    if (event.type === 'joined') {
      if (event.generation <= lastGeneration) return
      discard('generation'); pending.clear(); generation = lastGeneration = event.generation
      return
    }
    if (generation === undefined || generation !== event.generation) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) {
      discard(event.type); pending.clear()
      generation = undefined
    } else if (event.type === 'speechStart') {
      const id = ++serial
      pending.add(id)
      if (active && active.offset === active.pcm16.length) finish(active)
      else paused = active ?? paused
      active = undefined
      call.stopPlayback()
      publish('paused')
      return id
    } else if (event.type === 'playbackProgress' && active?.userId === event.userId) {
      if (Number.isSafeInteger(event.acceptedBytes) && event.acceptedBytes % 2 === 0
        && event.acceptedBytes >= active.offset - base && event.acceptedBytes <= active.pcm16.length - base) {
        if (!active.offset && event.acceptedBytes > 0) {
          active.onFirstFrame?.()
          if (!active.filler || active.filler === 'work') first?.(active.filler ?? active.kind ?? 'reply', active.refs ?? [])
        }
        active.offset = base + event.acceptedBytes
        if (active.offset) partial = active
        if (active.offset && !active.filler) audible = active.reply
      }
    } else if (event.type === 'playbackStopped' && active?.userId === event.userId) {
      const clip = active
      finish(clip)
      if (event.reason !== 'finished') return void discard(event.reason)
      if (clip.offset !== clip.pcm16.length) {
        if (clip.reply === undefined) silence()
        else drop(clip.reply, 'incomplete')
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
    stream(source: number, userId: string, meta?: Source, group?: Exclude<FillerGroup, 'late' | 'wait'>) {
      const id = ++serial, cut = new AbortController(), { signal } = cut
      let closed = false
      replies.set(id, { cut, kind: meta?.kind })
      if (source !== generation) drop(id, 'generation')
      if (group && source === generation) {
        stopFiller()
        waiting = { id, userId, refs: meta?.refs, late: 0, follow: group === 'neutral' ? 'wait' : 'late' }
        filler(group, id)
      }
      const enqueue = (clip: SpokenClip, done = false) => { if (!closed && !signal.aborted) say({ ...clip, ...meta }, source, userId, id, done) }
      return Object.assign((clip: SpokenClip) => enqueue(clip), {
        signal, cut: (reason?: string) => { drop(id, reason); pump() },
        close() { enqueue({ text: '', pcm16: Buffer.alloc(0) }, true); closed = true },
      })
    },
    playing: () => current()?.text ?? '',
    idle: () => !pending.size && !current() && !queue.length,
    speechDecision(source: number, id: number, decision: SpeechDecision) {
      if (source !== generation || !pending.delete(id)) return
      if (decision === 'stop') discard('stop')
      else if (decision === 'continued') {
        stopFiller()
        for (const [id, reply] of replies) if (reply.kind === 'intro') drop(id)
        if (audible !== undefined && current()?.kind !== 'arrival') drop(audible)
      }
      pump()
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

import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type FillerGroup } from './fillers.ts'
import type { SpokenClip } from './tts.ts'
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough'
type Source = { kind?: string; refs?: string[] }
interface Clip extends SpokenClip, Source { userId: string; offset: number; filler?: FillerGroup; onFirstFrame?(): void; reply?: number; done?: boolean }

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 1500, heard?: (text: string, kind: string, refs?: string[]) => void, first?: (kind: string, refs: string[]) => void) {
  const pick = fillerCycle(cached)
  const pending = new Set<number>()
  const replies = new Map<number, AbortController>()
  let waiting: { id: number; userId: string; refs?: string[]; late: number; timer?: NodeJS.Timeout } | undefined
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let serial = 0, speaking: number | undefined, audible: number | undefined
  let active: Clip | undefined
  let last: Clip | undefined
  let paused: Clip | undefined
  let base = 0

  const current = () => active ?? paused ?? (speaking === undefined ? undefined : last)

  function stopFiller(id?: number) {
    if (id !== undefined && id !== waiting?.id) return
    clearTimeout(waiting?.timer)
    waiting = undefined
    queue.splice(0, Infinity, ...queue.filter(clip => !clip.filler))
    if (id !== undefined && current()?.filler === 'work') return
    if (paused?.filler) paused = undefined
    if (active?.filler) silence()
  }

  function silence() {
    const stop = active || paused || speaking !== undefined
    active = paused = speaking = undefined
    if (stop) call.stopPlayback()
  }

  function drop(reply: number) {
    const dropped = replies.get(reply), next = paused ?? queue.find(clip => clip.reply === reply)
    stopFiller(reply)
    replies.delete(reply)
    dropped?.abort()
    queue.splice(0, Infinity, ...queue.filter(clip => clip.reply !== reply))
    if (current()?.reply !== reply) return
    if (audible === reply && !next?.done && (current()?.kind === 'reply' || current()?.kind === 'result'))
      heard?.('(말하다가 끊김)', 'interrupted')
    silence()
  }

  function discard() {
    for (const reply of replies.keys()) drop(reply)
    silence()
    queue.length = 0
  }

  function schedule(id: number) {
    if (waiting?.id !== id || waiting.timer || waiting.late >= 2) return
    waiting.timer = setTimeout(() => {
      if (waiting?.id !== id) return
      waiting.timer = undefined
      waiting.late++
      filler('late', id)
    }, waiting.late === 0 ? delayMs : 8000)
  }

  function finish(clip: Clip) {
    if (clip.stream === 'chunk' || clip.offset !== clip.pcm16.length) return
    const kind = clip.filler && clip.filler !== 'work' ? 'filler' : clip.filler ?? clip.kind ?? 'reply'
    heard?.(clip.text, kind, clip.refs)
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
      active = undefined
      discard()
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
      discard(); pending.clear(); generation = lastGeneration = event.generation
      return
    }
    if (generation === undefined || generation !== event.generation) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) {
      discard(); pending.clear()
      generation = undefined
    } else if (event.type === 'speechStart') {
      const id = ++serial
      pending.add(id)
      if (active && active.offset === active.pcm16.length) finish(active)
      else paused = active ?? paused
      active = undefined
      call.stopPlayback()
      return id
    } else if (event.type === 'playbackProgress' && active?.userId === event.userId) {
      if (Number.isSafeInteger(event.acceptedBytes) && event.acceptedBytes % 2 === 0
        && event.acceptedBytes >= active.offset - base && event.acceptedBytes <= active.pcm16.length - base) {
        if (!active.offset && event.acceptedBytes > 0) {
          active.onFirstFrame?.()
          if (!active.filler || active.filler === 'work') first?.(active.filler ?? active.kind ?? 'reply', active.refs ?? [])
        }
        active.offset = base + event.acceptedBytes
        if (active.offset && !active.filler) audible = active.reply
      }
    } else if (event.type === 'playbackStopped' && active?.userId === event.userId) {
      const clip = active
      active = undefined
      if (event.reason !== 'finished' || (clip.stream === 'chunk' && clip.offset !== clip.pcm16.length)) { discard(); return }
      finish(clip)
      pump()
    }
  }

  function say(clip: SpokenClip, source: number, userId: string, reply?: number, done = false) {
    if (source !== generation || (!clip.pcm16.length && clip.stream !== 'end' && !done) || clip.pcm16.length % 2) return
    if (reply !== undefined) stopFiller(reply)
    queue.push({ ...clip, userId, offset: 0, reply, done })
    pump()
  }

  return {
    observe, say,
    stream(source: number, userId: string, meta?: Source, group?: Exclude<FillerGroup, 'late'>) {
      const id = ++serial, cut = new AbortController(), { signal } = cut
      let closed = false
      replies.set(id, cut)
      if (group && source === generation) {
        stopFiller()
        waiting = { id, userId, refs: meta?.refs, late: 0 }
        filler(group, id)
      }
      const enqueue = (clip: SpokenClip, done = false) => { if (!closed && !signal.aborted) say({ ...clip, ...meta }, source, userId, id, done) }
      return Object.assign((clip: SpokenClip) => enqueue(clip), {
        signal, cut: () => { drop(id); pump() },
        close() { enqueue({ text: '', pcm16: Buffer.alloc(0) }, true); closed = true },
      })
    },
    playing: () => current()?.text ?? '',
    idle: () => !pending.size && !current() && !queue.length,
    speechDecision(source: number, id: number, decision: SpeechDecision) {
      if (source !== generation || !pending.delete(id)) return
      if (decision === 'stop') discard()
      else if (decision === 'continued') {
        stopFiller()
        const intro = [current(), ...queue].find(c => c?.kind === 'intro')
        if (intro?.reply !== undefined) drop(intro.reply)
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

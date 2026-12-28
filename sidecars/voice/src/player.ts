import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type FillerGroup } from './fillers.ts'
import type { SpokenClip } from './tts.ts'
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough'
interface Clip extends SpokenClip { userId: string; offset: number; filler?: 'first' | 'late'; reply?: number; done?: boolean }

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 1500, heard?: (text: string) => void) {
  const pick = fillerCycle()
  const pending = new Set<number>()
  const replies = new Map<number, { cut: AbortController; heard?: (text?: string) => void; waiting?: { userId: string; late: number; timer?: NodeJS.Timeout } }>()
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let serial = 0, speaking: number | undefined, audible: number | undefined
  let active: Clip | undefined
  let last: Clip | undefined
  let paused: Clip | undefined
  let base = 0

  const current = () => active ?? paused ?? (speaking === undefined ? undefined : last)

  function answered(id: number) {
    const reply = replies.get(id)
    clearTimeout(reply?.waiting?.timer)
    if (reply) reply.waiting = undefined
    queue.splice(0, Infinity, ...queue.filter(clip => clip.reply !== id || clip.filler !== 'late'))
  }

  function silence() {
    const stop = active || paused || speaking !== undefined
    active = paused = speaking = undefined
    if (stop) call.stopPlayback()
  }

  function drop(reply: number) {
    const dropped = replies.get(reply), next = paused ?? queue.find(clip => clip.reply === reply)
    answered(reply)
    replies.delete(reply)
    dropped?.cut.abort()
    queue.splice(0, Infinity, ...queue.filter(clip => clip.reply !== reply))
    if (current()?.reply !== reply) return
    if (audible === reply && !next?.done) dropped?.heard?.()
    silence()
  }

  function discard() {
    for (const reply of replies.keys()) drop(reply)
    silence()
    queue.length = 0
  }

  function schedule(id: number) {
    const waiting = replies.get(id)?.waiting
    if (!waiting || waiting.timer || waiting.late >= 2) return
    waiting.timer = setTimeout(() => {
      waiting.timer = undefined
      if (replies.get(id)?.waiting !== waiting) return
      waiting.late++
      filler('late', id)
    }, waiting.late === 0 ? delayMs : 8000)
  }

  function finish(clip: Clip) {
    if (clip.filler) { schedule(clip.reply!); return }
    if (clip.stream === 'chunk' || clip.offset !== clip.pcm16.length) return
    heard?.(clip.text)
    if (clip.reply !== undefined) replies.get(clip.reply)?.heard?.(clip.text)
  }

  function pump() {
    if (generation === undefined || active || pending.size) return
    const index = speaking === undefined ? 0 : queue.findIndex(clip => clip.reply === speaking)
    const clip = paused ?? (index < 0 ? undefined : queue.splice(index, 1)[0])
    paused = undefined
    if (!clip) return
    if (clip.filler && !cached(clip.text)) { schedule(clip.reply!); return pump() }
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
    const waiting = replies.get(id)?.waiting
    if (!waiting) return
    const clip = pick(group, text => {
      const pcm16 = cached(text)
      return pcm16?.length && pcm16.length % 2 === 0 ? pcm16 : undefined
    })
    if (clip) {
      queue.push({ text: clip.text, pcm16: clip.value, userId: waiting.userId, offset: 0, filler: group === 'late' ? 'late' : 'first', reply: id })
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
    if (reply !== undefined) answered(reply)
    queue.push({ ...clip, userId, offset: 0, reply, done })
    pump()
  }

  return {
    observe, say,
    stream(source: number, userId: string, heard?: (text?: string) => void, group?: Exclude<FillerGroup, 'late'>) {
      const id = ++serial, cut = new AbortController(), { signal } = cut
      let closed = false
      if (group && source === generation) for (const old of replies.keys()) answered(old)
      replies.set(id, { cut, heard, waiting: group && source === generation ? { userId, late: 0 } : undefined })
      if (group && source === generation) filler(group, id)
      const enqueue = (clip: SpokenClip, done = false) => { if (!closed && !signal.aborted) say(clip, source, userId, id, done) }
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
        if (paused?.filler) { schedule(paused.reply!); paused = undefined }
        else if (audible !== undefined) drop(audible)
        for (const clip of queue) if (clip.filler === 'late') schedule(clip.reply!)
        queue.splice(0, Infinity, ...queue.filter(clip => clip.filler !== 'late'))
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

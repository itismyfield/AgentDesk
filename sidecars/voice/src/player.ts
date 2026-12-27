import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type Classification } from './fillers.ts'
import { spokenHistory } from './spoken_history.ts'
import type { SpokenClip } from './tts.ts'
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough'
interface Clip extends SpokenClip { userId: string; offset: number; filler: boolean; sequence?: number; done?: boolean }

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 1500, heard?: (text: string) => void) {
  const history = spokenHistory()
  const pick = fillerCycle()
  const pending = new Map<string, number>()
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let request: { id: number; userId: string } | undefined
  let serial = 0, revision = 0, sequence: number | undefined
  let active: Clip | undefined
  let last: Clip | undefined
  let paused: Clip | undefined
  let base = 0
  let timer: NodeJS.Timeout | undefined
  let late = 0
  let waiting: string | undefined

  const current = () => active ?? paused ?? (sequence === undefined ? undefined : last)

  function cancelTimer() { clearTimeout(timer); timer = undefined }

  function discard() {
    cancelTimer()
    if (active || sequence !== undefined) { active = undefined; call.stopPlayback() }
    revision++
    sequence = undefined
    waiting = undefined
    request = undefined
    queue.length = 0
    paused = undefined
  }

  function schedule() {
    cancelTimer()
    if (!waiting || late >= 2 || pending.size || active || paused || queue.length) return
    timer = setTimeout(() => {
      timer = undefined
      if (!waiting || pending.size) return
      late++
      filler('late', waiting)
    }, late === 0 ? delayMs : 8000)
  }

  function finish(clip: Clip) {
    if (clip.filler || clip.stream === 'chunk' || clip.offset !== clip.pcm16.length) return
    history.confirm(clip.text)
    heard?.(clip.text)
  }

  function pump() {
    if (generation === undefined || active || pending.size) return
    const index = sequence === undefined ? 0 : queue.findIndex(clip => clip.sequence === sequence)
    const clip = paused ?? (index < 0 ? undefined : queue.splice(index, 1)[0])
    paused = undefined
    if (!clip) return schedule()
    sequence = clip.sequence
    if (clip.done) { sequence = undefined; call.stopPlayback(); return pump() }
    if (clip.offset === clip.pcm16.length && clip.stream !== 'end') { finish(clip); return pump() }
    base = clip.offset
    last = active = clip
    if (!call.play({ generation, userId: clip.userId, pcm16: clip.pcm16.subarray(base), stream: clip.stream })) {
      active = undefined
      discard()
    }
  }

  function filler(group: Exclude<Classification, 'stop'> | 'late', userId: string) {
    const clip = pick(group, text => {
      const pcm16 = cached(text)
      return pcm16?.length && pcm16.length % 2 === 0 ? pcm16 : undefined
    })
    if (clip) queue.push({ text: clip.text, pcm16: clip.value, userId, offset: 0, filler: true })
    pump()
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
      pending.set(event.userId, id)
      cancelTimer()
      if (active) { paused = active; active = undefined }
      call.stopPlayback()
      return id
    } else if (event.type === 'playbackProgress' && active?.userId === event.userId) {
      if (Number.isSafeInteger(event.acceptedBytes) && event.acceptedBytes % 2 === 0
        && event.acceptedBytes >= active.offset - base && event.acceptedBytes <= active.pcm16.length - base) {
        active.offset = base + event.acceptedBytes
      }
    } else if (event.type === 'playbackStopped' && active?.userId === event.userId) {
      const clip = active
      active = undefined
      if (event.reason !== 'finished' || (clip.stream === 'chunk' && clip.offset !== clip.pcm16.length)) { discard(); return }
      finish(clip)
      if (clip.stream === 'end') sequence = undefined
      pump()
    }
  }

  function say(clip: SpokenClip, source: number, userId: string, sequence?: number, done = false) {
    if (source !== generation || (!clip.pcm16.length && clip.stream !== 'end' && !done) || clip.pcm16.length % 2) return
    cancelTimer()
    waiting = undefined
    queue.push({ ...clip, userId, offset: 0, filler: false, sequence, done })
    pump()
  }

  return {
    observe, say,
    stream(source: number, userId: string) {
      const current = revision
      let id = ++serial, open = false, closed = false
      const enqueue = (clip: SpokenClip, done = false) => { if (!closed && revision === current) say(clip, source, userId, id, done) }
      return Object.assign((clip: SpokenClip) => {
        enqueue(clip)
        open = clip.stream !== 'end'
        if (!open) id = ++serial
      }, { current: () => !closed && current === revision, close() { if (open) enqueue({ text: '', pcm16: Buffer.alloc(0) }, true); open = false; closed = true } })
    },
    playing: () => current()?.text ?? '',
    speechDecision(source: number, userId: string, id: number, decision: SpeechDecision) {
      if (source !== generation || pending.get(userId) !== id) return
      pending.delete(userId)
      if (decision === 'continued' || decision === 'stop') discard()
      pump()
    },
    classified(kind: Classification, source: number, userId: string) {
      if (source !== generation || pending.size) return
      if (kind === 'stop') return discard()
      discard()
      const id = ++serial
      request = { id, userId }
      waiting = userId
      late = 0
      filler(kind, userId)
      return id
    },
    answer(clip: SpokenClip, source: number, userId: string, id: number) {
      if (request?.id === id && request.userId === userId) say(clip, source, userId)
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
    history: history.read,
  }
}

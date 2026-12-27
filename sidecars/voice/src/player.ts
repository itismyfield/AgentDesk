import type { VoiceCall, VoiceEvent } from './events.ts'
import { fillerCycle, type Classification } from './fillers.ts'
import { spokenHistory } from './spoken_history.ts'

export interface SpokenClip { text: string; pcm16: Buffer }
export type SpeechDecision = 'continued' | 'stop' | 'backchannel' | 'cough'
interface Clip extends SpokenClip { userId: string; offset: number; filler: boolean }

export function voicePlayer(call: VoiceCall, cached: (text: string) => Buffer | undefined, delayMs = 1500) {
  const history = spokenHistory()
  const pick = fillerCycle()
  const pending = new Map<string, number>()
  const queue: Clip[] = []
  let generation: number | undefined
  let lastGeneration = -1
  let request: { id: number; userId: string } | undefined
  let serial = 0
  let active: Clip | undefined
  let paused: Clip | undefined
  let base = 0
  let timer: NodeJS.Timeout | undefined
  let late = 0
  let waiting: string | undefined

  function cancelTimer() { clearTimeout(timer); timer = undefined }

  function discard() {
    cancelTimer()
    waiting = undefined
    request = undefined
    queue.length = 0
    paused = undefined
    if (active) { active = undefined; call.stopPlayback() }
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
    if (!clip.filler && clip.offset === clip.pcm16.length) history.confirm(clip.text)
  }

  function pump() {
    if (generation === undefined || active || pending.size) return
    const clip = paused ?? queue.shift()
    paused = undefined
    if (!clip) return schedule()
    if (clip.offset === clip.pcm16.length) { finish(clip); return pump() }
    base = clip.offset
    active = clip
    if (!call.play({ generation, userId: clip.userId, pcm16: clip.pcm16.subarray(base) })) {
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
      if (active) { paused = active; active = undefined; call.stopPlayback() }
      return id
    } else if (event.type === 'playbackProgress' && active?.userId === event.userId) {
      if (Number.isSafeInteger(event.acceptedBytes) && event.acceptedBytes % 2 === 0
        && event.acceptedBytes >= active.offset - base && event.acceptedBytes <= active.pcm16.length - base) {
        active.offset = base + event.acceptedBytes
      }
    } else if (event.type === 'playbackStopped' && active?.userId === event.userId) {
      const clip = active
      active = undefined
      if (event.reason !== 'finished') { discard(); return }
      finish(clip)
      pump()
    }
  }

  return {
    observe,
    playing: () => (active ?? paused)?.text ?? '',
    say(clip: SpokenClip, source: number, userId: string) {
      if (source !== generation) return
      queue.push({ ...clip, userId, offset: 0, filler: false })
      pump()
    },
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
      if (source !== generation || request?.id !== id || request.userId !== userId || !clip.pcm16.length || clip.pcm16.length % 2) return
      cancelTimer(); waiting = undefined
      queue.push({ ...clip, userId, offset: 0, filler: false })
      pump()
    },
    echoCandidate(text: string) {
      const clip = active ?? paused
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

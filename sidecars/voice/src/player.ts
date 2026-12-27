import type { VoiceCall, VoiceEvent } from './events.ts'
import type { Group } from './fillers.ts'
import { echo, heard, normalize, type Clip } from './spoken_history.ts'

export function createPlayer(call: VoiceCall, generation: number, userId: string,
  filler: (group: Group) => Clip, delayMs = 1500) {
  const history: string[] = []
  const queue: Clip[] = []
  let active: AbortController | undefined
  let timer: NodeJS.Timeout | undefined
  let playing = false
  let paused = false
  let left = false
  let filling = false
  let notices = 0
  let sent = 0

  function remember() {
    const clip = queue.shift()
    const line = !filling && clip && heard(clip, sent)
    if (line) history.push(line)
    sent = 0
  }

  function halt() {
    if (!playing) return
    playing = false
    call.stopPlayback()
  }

  function discard() {
    clearTimeout(timer)
    active?.abort()
    active = undefined
    halt()
    remember()
    queue.length = 0
    filling = paused = false
  }

  function play(): void {
    if (paused || playing || !queue.length) return
    const pcm16 = queue[0].pcm16.subarray(sent)
    if (!pcm16.length) return finish()
    playing = call.play({ userId, generation, pcm16 })
    if (!playing) discard()
  }

  function announce(group: Group) {
    filling = true
    queue.push(filler(group))
    play()
  }

  function finish() {
    playing = false
    remember()
    if (filling && !queue.length && notices < 2) {
      const delay = notices++ === 0 ? delayMs : 8000
      timer = setTimeout(() => announce('wait'), delay)
    }
    filling = false
    play()
  }

  function begin(group?: Exclude<Group, 'wait'> | 'stop') {
    discard()
    const controller = new AbortController()
    active = controller
    notices = 0
    if (left || group === 'stop') discard()
    else if (group) announce(group)
    return {
      history: history.slice(-8),
      signal: controller.signal,
      cancel() { if (active === controller) discard() },
      say(clip: Clip) {
        if (active !== controller) return
        clearTimeout(timer)
        queue.push(clip)
        play()
      },
    }
  }

  function event(e: VoiceEvent) {
    if (e.generation !== generation) return
    if (e.type === 'left') {
      left = true
      discard()
    } else if (playing && 'userId' in e && e.userId === userId) {
      if (e.type === 'sent') sent = Math.min(sent + 640, queue[0].pcm16.length)
      if (e.type === 'playbackStopped') {
        playing = false
        if (e.reason === 'finished') finish()
        else discard()
      }
    }
  }

  function pause() {
    paused = true
    halt()
  }

  function resolve(transcript: string, durationMs: number, owner = true) {
    const text = normalize(transcript)
    const stop = /^(멈춰|멈춰줘|그만|그만해|중지|스톱|정지|stop)$/.test(text)
    const feedback = durationMs < 800 && /^(응+|네+|어+|음+|아하|그래|맞아|기침)$/.test(text)
    if (left || !owner || !text || feedback || (!stop && sent && echo(text, queue[0].text))) {
      paused = false
      play()
      return 'ignore'
    }
    discard()
    return stop ? 'stop' : 'request'
  }

  return { begin, event, pause, resolve, history }
}

import { mock } from 'node:test'
import type { VoiceFrame } from '../src/events.ts'
import { phrases, rotate } from '../src/fillers.ts'
import { createPlayer } from '../src/player.ts'

export function clip(text: string, ...frames: number[]) {
  return { text, pcm16: Buffer.concat(frames.map(id => Buffer.alloc(640, id))) }
}

export function playback() {
  const heard: number[] = []
  const cache = new Map(Object.values(phrases).flat().map((line, i) => [line, clip(line, i + 1).pcm16] as const))
  let remaining: Buffer | undefined
  const source = { userId: 'owner', generation: 1 }
  const player = createPlayer({
    play(frame: VoiceFrame) {
      if (remaining) return false
      remaining = frame.pcm16
      return true
    },
    stopPlayback() {
      remaining = undefined
      player.event({ ...source, type: 'playbackStopped', reason: 'interrupted' })
    },
    leave() { throw new Error('unexpected disconnect') },
  }, 1, source.userId, rotate(cache))
  function send(count: number) {
    for (let i = 0; i < count && remaining; i++) {
      heard.push(remaining[0])
      remaining = remaining.subarray(640)
      player.event({ ...source, type: 'sent' })
      if (!remaining.length) {
        remaining = undefined
        player.event({ ...source, type: 'playbackStopped', reason: 'finished' })
      }
    }
  }
  return { player, heard, send }
}

if (import.meta.main) {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  const { player, send, heard } = playback()
  const output = player.begin('task')
  send(1)
  for (const ms of [1500, 8000]) {
    mock.timers.tick(ms)
    send(1)
  }
  output.say(clip('준비됐어.', 31, 32))
  send(1)
  player.pause()
  send(10)
  player.resolve('응', 200)
  send(1)
  console.log({ heard, history: player.history })
  mock.timers.reset()
}

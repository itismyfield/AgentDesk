import { voicePlayer } from '../src/player.ts'

const start = performance.now()
const pcm16 = Buffer.alloc(640)
let sent = 0
const player = voicePlayer({ play() { sent++; return true }, stopPlayback() {}, leave() {} }, () => pcm16)
player.observe({ type: 'joined', generation: 1 })
for (let i = 0; i < 1000; i++) {
  const id = player.classified('check', 1, 'fixture')!
  player.answer({ text: '시험', pcm16 }, 1, 'fixture', id)
  for (let j = 0; j < 2; j++) {
    player.observe({ type: 'playbackProgress', generation: 1, userId: 'fixture', acceptedBytes: 640 })
    player.observe({ type: 'playbackStopped', generation: 1, userId: 'fixture', reason: 'finished' })
  }
}
console.log(JSON.stringify({ fakePlaybackCalls: sent, elapsedMs: performance.now() - start }))

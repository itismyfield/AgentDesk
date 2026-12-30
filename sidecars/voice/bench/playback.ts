import { writeFileSync } from 'node:fs'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { listening, phraseClips } from '../src/fillers.ts'
import { discord } from '../src/gateway.ts'
import { speechVoice } from '../src/model_config.ts'
import { voicePlayer } from '../src/player.ts'

function measure(pcm: Buffer) {
  const samples = new Int16Array(pcm.buffer, pcm.byteOffset, pcm.length / 2)
  const pitches: number[] = []
  let power = 0, count = 0, peak = 0
  for (let i = 0; i + 960 <= samples.length; i += 960) {
    const frame = samples.subarray(i, i + 960)
    const energy = frame.reduce((sum, x) => sum + x * x, 0)
    if (energy < 960 * 200 ** 2) continue
    for (const x of frame) peak = Math.max(peak, Math.abs(x))
    power += energy
    count += frame.length
    let best = 0.55, pitch = 0
    for (let lag = 60; lag <= 300; lag += 3) {
      let cross = 0, norm = 0
      for (let j = lag; j < frame.length; j += 3) {
        const a = frame[j], b = frame[j - lag]
        cross += 2 * a * b
        norm += a * a + b * b
      }
      if (cross / norm > best + 0.01) { best = cross / norm; pitch = 24000 / lag }
    }
    if (pitch) pitches.push(pitch)
  }
  const rms = Math.sqrt(power / count)
  return { pitch: pitches.sort((a, b) => a - b)[pitches.length >> 1], rmsDb: 20 * Math.log10(rms / 32768), peak }
}
if (process.argv[2] === '--mix') {
  using db = openVoiceDb(discord.stateDir, true)
  const audio: Buffer[] = [], clips = phraseClips(new VoiceBudget(db))
  let start = 0
  for (const text of listening) {
    const data = clips.read(text)
    if (!data) throw new Error('검증한 문구를 먼저 준비해 주세요.')
    const seconds = data.length / 48000
    console.log(JSON.stringify({ part: audio.length / 2 + 1, start, seconds, ...measure(data) }))
    start += seconds + 0.25
    audio.push(data, Buffer.alloc(12000))
  }
  const pcm = Buffer.concat(audio)
  const header = Buffer.from('524946460000000057415645666d74201000000001000100c05d000080bb0000020010006461746100000000', 'hex')
  header.writeUInt32LE(pcm.length + 36, 4)
  header.writeUInt32LE(pcm.length, 40)
  writeFileSync(process.argv[3], Buffer.concat([header, pcm]), { mode: 0o600, flag: 'wx' })
  console.log(JSON.stringify({ voice: speechVoice, seconds: pcm.length / 48000 }))
} else benchmark()

function benchmark() {
  const start = performance.now()
  const pcm16 = Buffer.alloc(640)
  let sent = 0
  const player = voicePlayer({ play() { sent++; return true }, stopPlayback() {}, leave() {} }, () => pcm16)
  player.observe({ type: 'joined', generation: 1 })
  for (let i = 0; i < 1000; i++) {
    const play = player.stream(1, 'fixture')
    play({ text: '시험', pcm16 }); play.close()
    for (let j = 0; j < 2; j++) {
      player.observe({ type: 'playbackProgress', generation: 1, userId: 'fixture', acceptedBytes: 640 })
      player.observe({ type: 'playbackStopped', generation: 1, userId: 'fixture', reason: 'finished' })
    }
  }
  console.log(JSON.stringify({ fakePlaybackCalls: sent, elapsedMs: performance.now() - start }))
}

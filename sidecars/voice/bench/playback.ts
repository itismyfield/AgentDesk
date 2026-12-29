import { writeFileSync } from 'node:fs'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { listening, measure, phraseClips, sample, secondSample } from '../src/fillers.ts'
import { discord } from '../src/gateway.ts'
import { modelConfig, ttsModels } from '../src/model_config.ts'
import { amplify, liveGain } from '../src/tts.ts'
import { voicePlayer } from '../src/player.ts'

if (process.argv[2] === '--mix') {
  using db = openVoiceDb(discord.stateDir, true)
  const config = modelConfig(JSON.parse(process.env.VOICE_MODELS ?? '{}'))
  const audio: Buffer[] = []
  const budget = new VoiceBudget(db)
  let start = 0
  for (const tts of ttsModels) {
    const clips = phraseClips(budget, { ...config, tts })
    for (const text of listening) {
      const pcm = clips.read(text)
      if (!pcm) throw new Error('검증한 두 모델의 문구를 먼저 준비해 주세요.')
      const data = text === sample || text === secondSample ? amplify(pcm, liveGain(budget, tts, config.voice)) : pcm
      const { pitch, rmsDb, peak } = measure(data)
      const seconds = data.length / 48000
      console.log(JSON.stringify({ part: audio.length / 2 + 1, tts, start, seconds, pitch, rmsDb, peak }))
      start += seconds + 0.25
      audio.push(data, Buffer.alloc(12000))
    }
  }
  const pcm = Buffer.concat(audio)
  const header = Buffer.from('524946460000000057415645666d74201000000001000100c05d000080bb0000020010006461746100000000', 'hex')
  header.writeUInt32LE(pcm.length + 36, 4)
  header.writeUInt32LE(pcm.length, 40)
  writeFileSync(process.argv[3], Buffer.concat([header, pcm]), { mode: 0o600, flag: 'wx' })
  console.log(JSON.stringify({ models: ttsModels, seconds: pcm.length / 48000 }))
} else benchmark()

function benchmark() {
  const start = performance.now()
  const pcm16 = Buffer.alloc(640)
  let sent = 0
  const player = voicePlayer({ play() { sent++; return true }, stopPlayback() {}, leave() {} }, () => pcm16)
  player.observe({ type: 'joined', generation: 1 })
  for (let i = 0; i < 1000; i++) {
    const play = player.stream(1, 'fixture', undefined, 'check')
    play({ text: '시험', pcm16 }); play.close()
    for (let j = 0; j < 2; j++) {
      player.observe({ type: 'playbackProgress', generation: 1, userId: 'fixture', acceptedBytes: 640 })
      player.observe({ type: 'playbackStopped', generation: 1, userId: 'fixture', reason: 'finished' })
    }
  }
  console.log(JSON.stringify({ fakePlaybackCalls: sent, elapsedMs: performance.now() - start }))
}

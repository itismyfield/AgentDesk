import { setTimeout as wait } from 'node:timers/promises'
import phrases from '../config/phrases.ko.json' with { type: 'json' }
import type { VoiceBudget } from './budget.ts'
import { VoiceScope } from './classify.ts'
import type { Transcript } from './listen.ts'
import { clipSettings, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { amplify, synthesize } from './tts.ts'

export type FillerGroup = keyof typeof phrases
export const goodbye = '음성 사용 한도에 닿아서 통화를 마칠게. 하던 일은 글방에서 봐 줘.'
export const notice = '통화 내용은 이 방 채팅에 남아.'
export const written = '지금은 소리로 읽을 수 없어서 글로 남겼어.'
export const unanswered = '지금은 답을 못 했어.'
export const running = '지금 작업이 돌고 있어.'
export const absent = '지금 확인된 작업은 없어.'
export const sample = '오늘은 가까운 공원에서 잠깐 산책하는 게 좋겠어.'
export const secondSample = '해가 지기 전에 강가를 따라 천천히 걸어 봐.'
export const listening = [notice, phrases.think[0], sample, phrases.work[0], secondSample, goodbye]
export const phraseList = Object.freeze([...Object.values(phrases).flat(), goodbye, notice, written, unanswered, running, absent,
  '잘 못 들었어. 한 번만 다시 말해 줘.', '요청을 넘겼어. 진행 여부는 아직 몰라.', sample, secondSample])

export function fillerCycle(cached: (text: string) => Buffer | undefined) {
  const next = { check: 0, think: 0, work: 0, late: 0, neutral: 0, wait: 0 }
  return (group: FillerGroup) => {
    const list = phrases[group]
    for (let count = 0; count < list.length; count++) {
      const index = (next[group] + count) % list.length
      const text = list[index], pcm16 = cached(text)
      if (pcm16?.length && pcm16.length % 2 === 0)
        return { text, pcm16, filler: group, onFirstFrame: () => { next[group] = (index + 1) % list.length } }
    }
  }
}

export function phraseClips(budget: VoiceBudget, config: ModelConfig) {
  const settings = clipSettings(config.tts, config.voice)
  const read = budget.db.prepare('SELECT pcm FROM voice_clips WHERE text=? AND settings=?')
  const save = budget.db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm,gain,pitch) VALUES(?,?,?,?,?)')
  return {
    missing() {
      const rows = budget.db.prepare('SELECT text FROM voice_clips WHERE settings=? AND length(pcm)>0 AND length(pcm)%2=0')
      const ready = new Set(rows.all(settings).map(row => row.text))
      return phraseList.filter(text => !ready.has(text))
    },
    read(text: string) {
      const pcm = read.get(text, settings)?.pcm
      if (pcm instanceof Uint8Array && pcm.length && pcm.length % 2 === 0) return Buffer.from(pcm)
    },
    save(text: string, pcm: Buffer, gain: number, pitch: number) { save.run(text, settings, text === sample || text === secondSample ? pcm : amplify(pcm, gain), gain, pitch) },
  }
}

function resample(pcm: Buffer) {
  const out = Buffer.alloc(Math.floor(pcm.length / 3) * 2)
  for (let i = 0; i < out.length / 2; i++) {
    const pos = Math.floor(i * 1.5) * 2, a = pcm.readInt16LE(pos)
    const b = pos + 2 < pcm.length ? pcm.readInt16LE(pos + 2) : a
    out.writeInt16LE(i % 2 ? Math.round((a + b) / 2) : a, i * 2)
  }
  return out
}

export function measure(pcm: Buffer) {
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
  return { pitch: median(pitches), gain: 5193 / rms, rmsDb: 20 * Math.log10(rms / 32768), peak }
}
const median = (values: number[]) => values.sort((a, b) => a - b)[Math.floor(values.length / 2)]

export async function preparePhrases(budget: VoiceBudget, config: ModelConfig, io: VoiceTransport, transcribe: (pcm: Buffer) => Promise<Transcript>, ready?: () => Promise<unknown>) {
  const clips = phraseClips(budget, config)
  const scope = new VoiceScope({ ownerId: 'phrases', generation: 0, ownerVerified: true, externalConsent: true }, budget)
  const normalize = (text: string) => text.normalize('NFC').replace(/[\p{White_Space}\p{P}]/gu, '')
  const settings = clipSettings(config.tts, config.voice)
  const db = budget.db
  const skipped = phraseList.length - clips.missing().length
  let mismatched = 0
  try {
    if (skipped < phraseList.length) await ready?.()
    for (let attempt = 0; attempt < 2; attempt++) {
      let stopped = false
      const made = new Map<string, { pcm: Buffer; pitch: number; gain: number }>()
      for (const text of clips.missing()) {
        if (budget.spareSyntheses() <= 0 && budget.remaining() > 60_000) await wait(60_000)
        if (!budget.remaining() || budget.spareSyntheses() <= 0 || budget.available(config.tts) <= 0) break
        const result = await synthesize(scope, { userId: 'phrases', generation: 0, text, confidence: 1 }, config, text, io, { allowSwitch: false })
        if (!('clip' in result) || result.clip.model !== config.tts) { stopped = true; break }
        const pcm = result.clip.pcm16
        const { pitch, gain } = measure(pcm)
        if (!pitch || (text === notice && Math.abs(pcm.length / 48000 - 3) > 0.5)
            || normalize((await transcribe(resample(pcm))).text) !== normalize(text)) { mismatched++; continue }
        made.set(text, { pcm, gain, pitch })
      }
      const saved = db.prepare('SELECT pitch FROM voice_clips WHERE settings=? AND pitch>0').all(settings)
      const center = median([...saved.map(r => Number(r.pitch)), ...Array.from(made.values(), m => m.pitch)])
      for (const [text, { pcm, gain, pitch }] of made) {
        if (Math.abs(12 * Math.log2(pitch / center)) > 3) mismatched++
        else clips.save(text, pcm, gain, pitch)
      }
      if (stopped) break
    }
  } catch {} finally { scope.leave() }
  function report() {
    const remaining = clips.missing().length
    return { made: phraseList.length - skipped - remaining, skipped, mismatched, remaining }
  }
  return report()
}

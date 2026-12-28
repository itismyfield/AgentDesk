import { setTimeout as wait } from 'node:timers/promises'
import phrases from '../config/phrases.ko.json' with { type: 'json' }
import type { VoiceBudget } from './budget.ts'
import { VoiceScope } from './classify.ts'
import type { Transcript } from './listen.ts'
import type { ModelConfig, VoiceTransport } from './model_config.ts'
import { synthesize } from './tts.ts'

export type FillerGroup = keyof typeof phrases
export const goodbye = '음성 사용 한도에 닿아서 통화를 마칠게. 하던 일은 글방에서 봐 줘.'
export const phraseList = Object.freeze([...Object.values(phrases).flat(), goodbye])

export function fillerCycle(cached: (text: string) => Buffer | undefined) {
  const next = { check: 0, think: 0, work: 0, late: 0 }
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
  const settings = JSON.stringify([config.tts, config.voice])
  const read = budget.db.prepare('SELECT pcm FROM voice_clips WHERE text=? AND settings=?')
  const save = budget.db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
  return {
    read(text: string) {
      const pcm = read.get(text, settings)?.pcm
      if (pcm instanceof Uint8Array && pcm.length && pcm.length % 2 === 0) return Buffer.from(pcm)
    },
    save(text: string, pcm: Buffer) { save.run(text, settings, pcm) },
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

export async function preparePhrases(budget: VoiceBudget, config: ModelConfig, io: VoiceTransport, transcribe: (pcm: Buffer) => Promise<Transcript>, ready?: () => Promise<unknown>) {
  const clips = phraseClips(budget, config)
  const scope = new VoiceScope({ ownerId: 'phrases', generation: 0, ownerVerified: true, externalConsent: true }, budget)
  const normalize = (text: string) => text.normalize('NFC').replace(/[\p{White_Space}\p{P}]/gu, '')
  const missing = phraseList.filter(text => !clips.read(text)), skipped = phraseList.length - missing.length
  let made = 0, mismatched = 0
  try {
    if (missing.length) await ready?.()
    prepare: for (const text of missing) {
      for (let attempt = 0; attempt < 2; attempt++) {
        if (!budget.remaining() || budget.ttsModel(config.tts) !== config.tts) break prepare
        if (budget.spareSyntheses() <= 0) {
          if (budget.remaining() <= 60_000) break prepare
          await wait(60_000)
        }
        if (!budget.remaining() || budget.spareSyntheses() <= 0 || budget.ttsModel(config.tts) !== config.tts) break prepare
        const result = await synthesize(scope, { userId: 'phrases', generation: 0, text, confidence: 1 }, config, text, io, { allowSwitch: false })
        if (!('clip' in result) || result.clip.model !== config.tts) break prepare
        const heard = await transcribe(resample(result.clip.pcm16))
        if (normalize(heard.text) !== normalize(text)) { mismatched++; continue }
        clips.save(text, result.clip.pcm16)
        made++
        break
      }
    }
  } catch {} finally { scope.leave() }
  return { made, skipped, mismatched, remaining: phraseList.length - made - skipped }
}

import phrases from '../config/phrases.ko.json' with { type: 'json' }
import type { VoiceBudget } from './budget.ts'
import { VoiceScope } from './classify.ts'
import type { Transcript } from './listen.ts'
import { clipSettings, type VoiceTransport } from './model_config.ts'
import { synthesize } from './tts.ts'

const rounds = {
  check: [...phrases.check, ...phrases.late], think: [...phrases.think, ...phrases.late],
  neutral: [...phrases.neutral, ...phrases.wait],
}
export type FillerGroup = keyof typeof rounds
export const entrusting = '응, 알겠어.'
export const goodbye = '음성 사용 한도에 닿아서 통화를 마칠게. 하던 일은 글방에서 봐 줘.'
export const written = '지금은 소리로 읽을 수 없어서 글로 남겼어.'
export const unanswered = '지금은 답을 못 했어.'
export const running = '지금 작업이 돌고 있어.'
export const stillWorking = '아직 보고 있어.'
export const absent = '지금 확인된 작업은 없어.'
export const handed = '요청을 넘겼어. 진행 여부는 아직 몰라.'
export const listening = [phrases.think[0], entrusting, goodbye]
export const phraseList = Object.freeze([...Object.values(phrases).flat(), entrusting, goodbye, written, unanswered, running, stillWorking, absent, handed,
  '잘 못 들었어. 한 번만 다시 말해 줘.'])

export function fillerCycle(cached: (text: string) => Buffer | undefined, used: string[] = []) {
  return (group: FillerGroup) => {
    const ready = rounds[group].flatMap(text => {
      const pcm16 = cached(text)
      return pcm16?.length && pcm16.length % 2 === 0 ? [{ text, pcm16, filler: true, onFirstFrame: () => { used.push(text) } }] : []
    })
    return ready.sort((a, b) => used.lastIndexOf(a.text) - used.lastIndexOf(b.text))[0]
  }
}

export function phraseClips({ db }: VoiceBudget) {
  const read = db.prepare('SELECT pcm FROM voice_clips WHERE text=? AND settings=?')
  const save = db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
  const clips = {
    missing: () => phraseList.filter(text => !clips.read(text)),
    read(text: string) {
      const pcm = read.get(text, clipSettings)?.pcm
      if (pcm instanceof Uint8Array && pcm.length && pcm.length % 2 === 0) return Buffer.from(pcm)
    },
    save(text: string, pcm: Buffer) { save.run(text, clipSettings, pcm) },
  }
  return clips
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

export async function preparePhrases(budget: VoiceBudget, io: Pick<VoiceTransport, 'speech'>, transcribe: (pcm: Buffer) => Promise<Transcript>, ready?: () => Promise<unknown>) {
  const clips = phraseClips(budget)
  const scope = new VoiceScope({ ownerId: 'phrases', generation: 0, ownerVerified: true, externalConsent: true }, budget)
  const normalize = (text: string) => text.normalize('NFC').replace(/[\p{White_Space}\p{P}]/gu, '')
  const skipped = phraseList.length - clips.missing().length
  let mismatched = 0
  try {
    if (skipped < phraseList.length) await ready?.()
    for (let attempt = 0; attempt < 2; attempt++) for (const text of clips.missing()) {
      const result = await synthesize(scope, { userId: 'phrases', generation: 0, text, confidence: 1 }, text, io)
      if (!('clip' in result)) break
      const { pcm16 } = result.clip
      if (normalize((await transcribe(resample(pcm16))).text) === normalize(text)) clips.save(text, pcm16)
      else mismatched++
    }
  } catch {} finally { scope.leave() }
  const remaining = clips.missing().length
  return { made: phraseList.length - skipped - remaining, skipped, mismatched, remaining }
}

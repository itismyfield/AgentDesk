import { clipSettings, style, measuredUsage, modelConfig, ttsFrameBytes, ttsSampleRate, type InteractionRequest, type ModelConfig, type Usage, type VoiceTransport } from './model_config.ts'
import type { Utterance, VoiceScope } from './classify.ts'

export interface SpokenClip { text: string; pcm16: Buffer; usage?: Usage; model?: string; stream?: 'chunk' | 'end' }
export type Synthesis = { clip: SpokenClip } | { error: 'rate-limit' | 'external' | 'cancelled' }
type Output = { signal?: AbortSignal; play?: (clip: SpokenClip) => void; allowSwitch?: boolean }

export function liveGain(budget: VoiceScope['budget'], model: string, voice: string) {
  const gains = budget.db.prepare('SELECT gain FROM voice_clips WHERE settings=? AND gain>0 ORDER BY gain').all(clipSettings(model, voice))
  return Number(gains[Math.floor(gains.length / 2)]?.gain ?? 1)
}

export function amplify(pcm: Buffer, gain: number) {
  if (gain === 1) return pcm
  const out = Buffer.alloc(pcm.length)
  for (let i = 0; i < pcm.length; i += 2)
    out.writeInt16LE(Math.max(-32768, Math.min(32767, Math.round(pcm.readInt16LE(i) * gain))), i)
  return out
}

export async function synthesize(scope: VoiceScope, u: Utterance, settings: ModelConfig, text: string, io: VoiceTransport, output: Output): Promise<Synthesis> {
  const { signal: requestSignal, play } = output
  const { tts: preferred, voice } = modelConfig(settings)
  if (!text.trim() || Buffer.byteLength(text) > 8192 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
  let bytes = 0, gain = 1
  const frames: Buffer[] = []
  let pending: Buffer = Buffer.alloc(0), playbackFailed = false
  function emit(pcm16: Buffer, stream: 'chunk' | 'end') {
    if (playbackFailed) return
    try { play?.({ text, pcm16: amplify(pcm16, gain), stream }) } catch { playbackFailed = true }
  }
  try {
    const model = !play && output.allowSwitch === false ? preferred : scope.budget.ttsModel(preferred)
    if (!model) return { error: 'rate-limit' }
    if (play) gain = liveGain(scope.budget, model, voice)
    const request: InteractionRequest = {
      model, style, input: text, store: false, stream: true,
      generation_config: { speech_config: [{ voice }] },
      response_format: { type: 'audio', mime_type: 'audio/l16', sample_rate: ttsSampleRate },
    }
    const { signal, settle } = scope.begin(u, model, request, requestSignal)
    for await (const evt of io.interaction('/v1beta/interactions', request, signal)) {
      if (evt.type === 'error') {
        settle(undefined, evt.status, evt.rejected === true && !bytes)
        const daily = evt.status === 429 && evt.daily
        if (daily) scope.budget.exhaust(model)
        if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
        if (daily && !bytes && output.allowSwitch !== false)
          return synthesize(scope, u, settings, text, io, { ...output, allowSwitch: false })
        return { error: evt.status === 429 ? 'rate-limit' : 'external' }
      }
      if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
      if (evt.type === 'audio') {
        if (!Buffer.isBuffer(evt.pcm16) || (bytes += evt.pcm16.length) > 21_000_000) return { error: 'external' }
        frames.push(evt.pcm16)
        if (play) {
          pending = Buffer.concat([pending, evt.pcm16])
          const length = pending.length - pending.length % ttsFrameBytes
          if (length) emit(pending.subarray(0, length), 'chunk')
          pending = pending.subarray(length)
        }
      } else if (evt.type === 'complete') {
        const usage = measuredUsage(evt.usage, bytes * 1000 / (ttsSampleRate * 2))
        settle(usage)
        if (!bytes || bytes % 2 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'external' }
        emit(pending, 'end')
        if (playbackFailed) return { error: 'external' }
        return { clip: { text, pcm16: amplify(Buffer.concat(frames), gain), usage, model } }
      }
    }
  } catch { return scope.accepts(u) && !requestSignal?.aborted ? { error: 'external' } : { error: 'cancelled' } }
  return { error: 'external' }
}

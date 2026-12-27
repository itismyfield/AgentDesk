import { measuredUsage, modelConfig, type InteractionRequest, type ModelConfig, type Usage, type VoiceTransport } from './model_config.ts'
import type { Settlement } from './budget.ts'
import type { Utterance, VoiceScope } from './classify.ts'

export interface SpokenClip { text: string; pcm16: Buffer; usage?: Usage }
export type Synthesis = { clip: SpokenClip } | { error: 'rate-limit' | 'external' | 'cancelled' }

export async function synthesize(scope: VoiceScope, u: Utterance, settings: ModelConfig, text: string, io: VoiceTransport, requestSignal?: AbortSignal): Promise<Synthesis> {
  const config = modelConfig(settings)
  if (!text.trim() || Buffer.byteLength(text) > 8192 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
  let bytes = 0, finish: Settlement | undefined
  const frames: Buffer[] = []
  try {
    const request: InteractionRequest = {
      model: config.tts, input: text, store: false, stream: true,
      generation_config: { speech_config: [{ voice: config.voice }] },
      response_format: { type: 'audio', mime_type: 'audio/l16', sample_rate: 16000 },
    }
    const { signal, settle } = scope.begin(u, config.tts, requestSignal)
    finish = settle
    for await (const evt of io.interaction('/v1beta/interactions', request, signal)) {
      if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
      if (evt.type === 'error') {
        if (evt.status === 429) scope.synthesisRateLimits++
        settle(undefined,evt.status === 429 ? 'rate-limit' : 'error')
        return { error: evt.status === 429 ? 'rate-limit' : 'external' }
      }
      if (evt.type === 'audio') {
        if (!Buffer.isBuffer(evt.pcm16) || (bytes += evt.pcm16.length) > 21_000_000) return { error: 'external' }
        frames.push(evt.pcm16)
      } else if (evt.type === 'complete') {
        const usage = measuredUsage(evt.usage, bytes / 32)
        settle(usage)
        if (!bytes || bytes % 2 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'external' }
        return { clip: { text, pcm16: Buffer.concat(frames), usage } }
      }
    }
  } catch { return { error: scope.accepts(u) ? 'external' : 'cancelled' } } finally { finish?.(undefined,'cancelled') }
  return { error: 'external' }
}

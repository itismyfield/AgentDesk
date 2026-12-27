import { measuredUsage, modelConfig, ttsFrameBytes, ttsModels, ttsSampleRate, type InteractionRequest, type ModelConfig, type Usage, type VoiceTransport } from './model_config.ts'
import type { Utterance, VoiceScope } from './classify.ts'

export interface SpokenClip { text: string; pcm16: Buffer; usage?: Usage; stream?: 'chunk' | 'end' }
export type Synthesis = { clip: SpokenClip } | { error: 'daily-limit' | 'rate-limit' | 'external' | 'cancelled'; unspoken?: boolean }

export async function synthesize(scope: VoiceScope, u: Utterance, settings: ModelConfig, text: string, io: VoiceTransport, requestSignal?: AbortSignal, play?: (clip: SpokenClip) => void, canRetry = () => true, retry = true): Promise<Synthesis> {
  const preferred = modelConfig(settings)
  if (!text.trim() || Buffer.byteLength(text) > 8192 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
  const tts = [preferred.tts, ...ttsModels].find(model => scope.budget.available(model))
  if (!tts) return { error: 'daily-limit', unspoken: true }
  let bytes = 0
  const frames: Buffer[] = []
  let pending: Buffer = Buffer.alloc(0), playbackFailed = false
  function emit(pcm16: Buffer, stream: 'chunk' | 'end') {
    if (playbackFailed) return
    try { play?.({ text, pcm16, stream }) } catch { playbackFailed = true }
  }
  try {
    const request: InteractionRequest = {
      model: tts, input: text, store: false, stream: true,
      generation_config: { speech_config: [{ voice: preferred.voice }] },
      response_format: { type: 'audio', mime_type: 'audio/l16', sample_rate: ttsSampleRate },
    }
    const { signal, settle } = scope.begin(u, tts, request, requestSignal)
    for await (const evt of io.interaction('/v1beta/interactions', request, signal)) {
      if (evt.type === 'error') {
        const rejected = evt.status === 429 && evt.rejected === true && !bytes
        settle(undefined, evt.status, rejected)
        if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
        if (rejected && (evt.dailyMs || retry)) {
          if (evt.dailyMs) scope.budget.pause(tts, evt.dailyMs)
          else await new Promise<void>(resolve => setTimeout(resolve, 1000))
          if (!canRetry() || !scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
          return synthesize(scope, u, settings, text, io, requestSignal, play, canRetry, retry && !!evt.dailyMs)
        }
        return { error: evt.status === 429 ? 'rate-limit' : 'external', unspoken: !bytes }
      }
      if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
      if (evt.type === 'audio') {
        if (!Buffer.isBuffer(evt.pcm16) || (bytes += evt.pcm16.length) > 21_000_000) return { error: 'external', unspoken: !bytes }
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
        if (!bytes || bytes % 2 || !scope.accepts(u) || requestSignal?.aborted) return { error: 'external', unspoken: !bytes }
        emit(pending, 'end')
        if (playbackFailed) return { error: 'external' }
        return { clip: { text, pcm16: Buffer.concat(frames), usage } }
      }
    }
  } catch { return scope.accepts(u) && !requestSignal?.aborted ? { error: 'external', unspoken: !bytes } : { error: 'cancelled' } }
  return { error: 'external', unspoken: !bytes }
}

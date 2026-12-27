import { answerOutputLimit, measuredUsage, modelConfig, type InteractionRequest, type ModelConfig, type Usage, type VoiceTransport } from './model_config.ts'
import type { VoiceScope, Utterance } from './classify.ts'
import { synthesize, type SpokenClip, type Synthesis } from './tts.ts'

export type AnswerResult = { text: string; completed: boolean; usage?: Usage; audio: 'ready' | 'daily-limit' | 'rate-limit' | 'external' | 'cancelled'; firstTextMs?: number; firstClipMs?: number; unspoken?: string }
const segmenter = new Intl.Segmenter('ko', { granularity: 'sentence' })

function firstSentence(text: string): string | undefined {
  const it = segmenter.segment(text)[Symbol.iterator]()
  const first = it.next()
  return !first.done && !it.next().done ? first.value.segment : undefined
}

export async function answer(scope: VoiceScope, u: Utterance, settings: ModelConfig, io: VoiceTransport,
  play: (clip: SpokenClip) => void, split = true, requestSignal?: AbortSignal, heard = '', canRetry = () => true): Promise<AnswerResult> {
  const config = modelConfig(settings)
  const start = performance.now(), generation = new AbortController()
  const cancellation = requestSignal ? AbortSignal.any([generation.signal, requestSignal]) : generation.signal
  const timing: { firstTextMs?: number; firstClipMs?: number } = {}
  let text = '', prefix = '', completed = false, usage: Usage | undefined
  let first: Promise<Synthesis> | undefined
  async function speak(part: string): Promise<Synthesis> {
    return synthesize(scope, u, config, part, io, cancellation, clip => {
      if (!scope.accepts(u) || cancellation.aborted) return
      timing.firstClipMs ??= performance.now() - start
      play(clip)
    }, canRetry)
  }
  try {
    const request: InteractionRequest = {
      model: config.model, input: JSON.stringify({ heard: heard.slice(-4096), request: u.text }), store: false, stream: true, tools: [],
      system_instruction: '도구 없이 답변한다. 짧게 말하고 수행하지 않은 작업을 했다고 말하지 않는다. heard는 이전에 재생을 확인한 말이다.',
      generation_config: { thinking_level: config.effort, max_output_tokens: answerOutputLimit },
      response_format: { type: 'text' },
    }
    const { signal, settle } = scope.begin(u, config.model, request, cancellation)
    for await (const evt of io.interaction('/v1beta/interactions', request, signal)) {
      if (evt.type === 'error') { settle(undefined, evt.status, evt.rejected === true && !text); break }
      if (signal.aborted || !scope.accepts(u)) break
      if (evt.type === 'text') {
        if (evt.text) timing.firstTextMs ??= performance.now() - start
        text += evt.text
        if (Buffer.byteLength(text) > 8192) break
        const segment = split && !first ? firstSentence(text) : undefined
        if (segment?.trim()) {
          prefix = segment
          first = speak(prefix)
        }
      } else if (evt.type === 'complete') {
        usage = measuredUsage(evt.usage)
        settle(usage)
        completed = !!text.trim()
        break
      }
    }
  } catch {}
  if (!completed) generation.abort()
  const previous = first && await first
  if (previous && 'error' in previous) return { text, completed, usage, ...timing, audio: previous.error, unspoken: completed && previous.unspoken ? text : undefined }
  if (!completed || !scope.accepts(u) || requestSignal?.aborted) return { text, completed, usage, ...timing, audio: 'cancelled' }
  const remaining = text.slice(prefix.length)
  if (!remaining.trim()) return { text, completed, usage, ...timing, audio: 'ready' }
  const result = await speak(remaining)
  return { text, completed, usage, ...timing, audio: 'error' in result ? result.error : 'ready', unspoken: 'error' in result && result.unspoken ? remaining : undefined }
}

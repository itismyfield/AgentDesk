import { answerOutputLimit, measuredUsage, modelConfig, type InteractionRequest, type ModelConfig, type Usage, type VoiceTransport } from './model_config.ts'
import type { Settlement } from './budget.ts'
import type { VoiceScope, Utterance } from './classify.ts'
import { synthesize, type SpokenClip, type Synthesis } from './tts.ts'

export type AnswerResult = { text: string; completed: boolean; usage?: Usage; audio: 'ready' | 'rate-limit' | 'external' | 'cancelled'; firstTextMs?: number; firstClipMs?: number }
const segmenter = new Intl.Segmenter('ko', { granularity: 'sentence' })

function firstSentence(text: string): string | undefined {
  const it = segmenter.segment(text)[Symbol.iterator]()
  const first = it.next()
  return !first.done && !it.next().done ? first.value.segment : undefined
}

export async function answer(scope: VoiceScope, u: Utterance, settings: ModelConfig, io: VoiceTransport,
  play: (clip: SpokenClip) => void, split = true, requestSignal?: AbortSignal, heard = ''): Promise<AnswerResult> {
  const config = modelConfig(settings)
  const start = performance.now(), generation = new AbortController()
  const cancellation = requestSignal ? AbortSignal.any([generation.signal, requestSignal]) : generation.signal
  const timing: { firstTextMs?: number; firstClipMs?: number } = {}
  let text = '', prefix = '', completed = false, usage: Usage | undefined
  let first: Promise<Synthesis> | undefined, finish: Settlement | undefined
  async function speak(part: string): Promise<Synthesis> {
    const result = await synthesize(scope, u, config, part, io, cancellation)
    if ('clip' in result) {
      if (!scope.accepts(u) || cancellation.aborted) return { error: 'cancelled' }
      try { timing.firstClipMs ??= performance.now() - start; play(result.clip) } catch { return { error: 'external' } }
    }
    return result
  }
  try {
    const request: InteractionRequest = {
      model: config.model, input: JSON.stringify({ heard: heard.slice(-4096), request: u.text }), store: false, stream: true, tools: [],
      system_instruction: '도구 없이 답변한다. 짧게 말하고 수행하지 않은 작업을 했다고 말하지 않는다. heard는 이전에 재생을 확인한 말이다.',
      generation_config: { thinking_level: config.effort, max_output_tokens: answerOutputLimit },
      response_format: { type: 'text' },
    }
    const { signal, settle } = scope.begin(u, config.model, cancellation)
    finish = settle
    for await (const evt of io.interaction('/v1beta/interactions', request, signal)) {
      if (evt.type === 'error') { settle(undefined,evt.status === 429 ? 'rate-limit' : 'error'); break }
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
  } catch {} finally { finish?.(undefined,'cancelled') }
  if (!completed) generation.abort()
  const previous = first && await first
  if (previous && 'error' in previous) return { text, completed, usage, ...timing, audio: previous.error }
  if (!completed || !scope.accepts(u) || requestSignal?.aborted) return { text, completed, usage, ...timing, audio: 'cancelled' }
  const remaining = text.slice(prefix.length)
  if (!remaining.trim()) return { text, completed, usage, ...timing, audio: 'ready' }
  const result = await speak(remaining)
  return { text, completed, usage, ...timing, audio: 'error' in result ? result.error : 'ready' }
}

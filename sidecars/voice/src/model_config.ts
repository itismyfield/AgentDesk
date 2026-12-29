export type Effort = 'minimal' | 'low' | 'medium' | 'high'
export const ttsModels = ['gemini-3.8-flash-lite-tts', 'gemini-3.8-flash-tts'] as const
export interface ModelConfig {
  provider: 'gemini'
  model: 'gemini-helium' | 'gemini-3.5-flash-lite'
  effort: Effort
  tts: typeof ttsModels[number]
  voice: string
}

export function modelConfig(input: Partial<ModelConfig> = {}): Readonly<ModelConfig> {
  const value: ModelConfig = { provider: 'gemini', model: 'gemini-helium', effort: 'medium',
    tts: 'gemini-3.8-flash-lite-tts', voice: 'Kore', ...input }
  if (value.provider !== 'gemini' || !['gemini-helium', 'gemini-3.5-flash-lite'].includes(value.model)
    || !['minimal', 'low', 'medium', 'high'].includes(value.effort)
    || !ttsModels.includes(value.tts) || !/^[A-Za-z]{1,32}$/.test(value.voice)) {
    throw new Error('unsupported voice model configuration')
  }
  return Object.freeze(value)
}

export interface Usage {
  inputTokens: number
  outputTokens: number
  thoughtTokens: number
  audioMs?: number
}
export type MeteredModel = ModelConfig['model'] | ModelConfig['tts'] | 'gemini-decision-2'

export const answerOutputLimit = 8192
export const ttsSampleRate = 24000
export const style = '차분한 한국어 반말로 한 사람에게 이야기하듯, 일정한 중간 높이와 보통 속도로 또렷하게.'
export const clipSettings = (model: string, voice: string) => JSON.stringify([model, voice, style, ttsSampleRate, 'rms-16-v1'])
export const ttsPerMinute = 10
export const ttsFrameBytes = ttsSampleRate * 2 / 50

export function price(model: MeteredModel, now: number): { input: number; output: number; maxOutput: number } {
  switch (model) {
    case 'gemini-helium': return { input: 1.5, output: 7.5, maxOutput: answerOutputLimit }
    case 'gemini-3.5-flash-lite': return { input: 0.3, output: 2.5, maxOutput: answerOutputLimit }
    case 'gemini-decision-2': return { input: 0.1, output: 0, maxOutput: 0 }
    case 'gemini-3.8-flash-lite-tts':
    case 'gemini-3.8-flash-tts': {
      const newYear = now >= Date.UTC(2027, 0, 1)
      const output = model === 'gemini-3.8-flash-tts' ? 9 : 6
      return { input: newYear ? 1 : 0.5, output: output * (newYear ? 2 : 1), maxOutput: 16_384 }
    }
    default: throw new Error('unknown voice model price')
  }
}

export function measuredUsage(raw: unknown, audioMs?: number): Usage | undefined {
  if (!raw || typeof raw !== 'object') return
  const { total_input_tokens: inputTokens, total_output_tokens: outputTokens,
    total_thought_tokens: thoughtTokens = 0, total_tokens: total } = raw as Record<string, number>
  if (![inputTokens, outputTokens, thoughtTokens, total].every(n => Number.isSafeInteger(n) && n >= 0)
    || total !== inputTokens + outputTokens + thoughtTokens) return
  return { inputTokens, outputTokens, thoughtTokens, audioMs }
}

export interface InteractionRequest {
  model: ModelConfig['model'] | ModelConfig['tts']
  input: string
  style?: string
  store: false
  tools?: []
  system_instruction?: string
  stream: true
  generation_config: { thinking_level?: Effort; max_output_tokens?: number; speech_config?: { voice: string }[] }
  response_format: { type: 'text' } | { type: 'audio'; mime_type: 'audio/l16'; sample_rate: typeof ttsSampleRate }
}
export type InteractionEvent =
  | { type: 'text'; text: string }
  | { type: 'audio'; pcm16: Buffer }
  | { type: 'complete'; usage: unknown }
  | { type: 'error'; status: number; rejected?: boolean; daily?: boolean }
export interface VoiceTransport {
  decision(path: '/api/decision', body: unknown, signal: AbortSignal): Promise<{ status: number; body: unknown }>
  interaction(path: '/v1beta/interactions', body: InteractionRequest, signal: AbortSignal): AsyncIterable<InteractionEvent>
}

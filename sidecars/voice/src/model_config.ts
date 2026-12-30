export type Effort = 'minimal' | 'low' | 'medium' | 'high'
export interface ModelConfig {
  provider: 'gemini'
  model: 'gemini-helium' | 'gemini-3.5-flash-lite'
  effort: Effort
}

export function modelConfig(input: Partial<ModelConfig> = {}): Readonly<ModelConfig> {
  const value: ModelConfig = { provider: 'gemini', model: 'gemini-helium', effort: 'minimal', ...input }
  if (value.provider !== 'gemini' || !['gemini-helium', 'gemini-3.5-flash-lite'].includes(value.model)
    || !['minimal', 'low', 'medium', 'high'].includes(value.effort)) {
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
export const speechVoice = 'ko-KR-Chirp3-HD-Kore'
export type MeteredModel = ModelConfig['model'] | 'gemini-decision-2' | typeof speechVoice

export const answerOutputLimit = 8192
export const ttsSampleRate = 24000
export const clipSettings = JSON.stringify([speechVoice, ttsSampleRate])
export const speechPrice = { freeChars: 1_000_000, microsPerChar: 30 }
export const ttsFrameBytes = ttsSampleRate * 2 / 50

export function price(model: MeteredModel): { input: number; output: number; maxOutput: number } {
  switch (model) {
    case 'gemini-helium': return { input: 1.5, output: 7.5, maxOutput: answerOutputLimit }
    case 'gemini-3.5-flash-lite': return { input: 0.3, output: 2.5, maxOutput: answerOutputLimit }
    case 'gemini-decision-2': return { input: 0.1, output: 0, maxOutput: 0 }
    default: throw new Error('unknown voice model price')
  }
}

export function measuredUsage(raw: unknown): Usage | undefined {
  if (!raw || typeof raw !== 'object') return
  const { total_input_tokens: inputTokens, total_output_tokens: outputTokens,
    total_thought_tokens: thoughtTokens = 0, total_tokens: total } = raw as Record<string, number>
  if (![inputTokens, outputTokens, thoughtTokens, total].every(n => Number.isSafeInteger(n) && n >= 0)
    || total !== inputTokens + outputTokens + thoughtTokens) return
  return { inputTokens, outputTokens, thoughtTokens }
}

export interface InteractionRequest {
  model: ModelConfig['model']
  input: string
  store: false
  tools: []
  system_instruction: string
  stream: true
  generation_config: { thinking_level: Effort; max_output_tokens: number }
  response_format: { type: 'text' }
}
export type InteractionEvent =
  | { type: 'text'; text: string }
  | { type: 'complete'; usage: unknown }
  | { type: 'error'; status: number; rejected?: boolean }
export type SpeechEvent = { type: 'audio'; pcm16: Buffer } | { type: 'error'; status: number; rejected: boolean }
export interface VoiceTransport {
  decision(path: '/api/decision', body: unknown, signal: AbortSignal): Promise<{ status: number; body: unknown }>
  interaction(path: '/v1beta/interactions', body: InteractionRequest, signal: AbortSignal): AsyncIterable<InteractionEvent>
  speech(text: string, signal: AbortSignal): AsyncIterable<SpeechEvent>
}

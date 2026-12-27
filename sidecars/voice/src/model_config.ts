export interface Usage {
  model: string
  input?: number
  output?: number
  thoughts?: number
  audioSeconds: number
  usd?: number
}

export type Reserve = (model: string) => (usage: Usage) => void
type Tokens = { total_input_tokens?: number; total_output_tokens?: number; total_thought_tokens?: number; total_tokens?: number }
type Provider = (body: object, delta: (part: { type: string; text?: string; data?: string }) => void,
  signal: AbortSignal) => Promise<Tokens | undefined>

export function gemini(key = process.env.GEMINI_API_KEY, send = fetch): Provider {
  return async (body, delta, signal) => {
    if (!key) throw new Error('GEMINI_API_KEY required')
    const response = await send('https://generativelanguage.googleapis.com/v1beta/interactions', {
      method: 'POST', signal, redirect: 'error',
      headers: { 'content-type': 'application/json', 'x-goog-api-key': key },
      body: JSON.stringify({ ...body, stream: true, store: false }),
    })
    if (!response.ok || !response.body) throw new Error('Gemini HTTP', { cause: response.status })
    const decoder = new TextDecoder()
    let pending = ''
    for await (const chunk of response.body) {
      const lines = (pending + decoder.decode(chunk, { stream: true })).split('\n')
      pending = lines.pop()!
      for (const line of lines) {
        if (!line.startsWith('data:')) continue
        const event = JSON.parse(line.slice(5))
        if (event.event_type === 'step.delta') delta(event.delta)
        if (event.event_type === 'interaction.completed' && event.interaction.status === 'completed')
          return event.interaction.usage
        if (event.event_type === 'error') throw new Error('stream failed', { cause: event.error?.code })
      }
    }
    throw new Error('incomplete stream')
  }
}

const defaults = {
  provider: 'gemini', model: 'gemini-helium', effort: 'medium',
  engine: 'gemini-3.8-flash-lite-tts', voice: 'Kore',
  minutes: 60, monthlyUsd: 20,
}

export function createModels(reserve: Reserve, options: Partial<typeof defaults> = {},
  providers: Record<string, Provider> = { gemini: gemini() }) {
  const config = { ...defaults, ...options }
  const { model, engine, provider, effort, voice } = config
  const year = Date.now() >= Date.UTC(2027, 0, 1) ? 2 : 1
  const textRates = new Map([['gemini-helium', [1.5, 7.5]], ['gemini-3.5-flash-lite', [0.3, 2.5]]])
  const audioRates = new Map([
    ['gemini-3.8-flash-lite-tts', [0.5 * year, 6 * year]], ['gemini-3.8-flash-tts', [0.5 * year, 9 * year]],
  ])
  if (!textRates.has(model) || !audioRates.has(engine) || !Object.hasOwn(providers, provider) ||
      !providers.gemini || !['low', 'medium', 'high'].includes(effort) || !voice.trim())
    throw new Error('unsupported voice configuration')
  let rateLimits = 0

  async function run(audio: boolean, input: string, receive: (value: string) => void, stop?: AbortSignal) {
    const name = audio ? engine : model
    const [inRate, outRate] = (audio ? audioRates : textRates).get(name)!
    const request = audio
      ? { response_format: { type: 'audio', mime_type: 'audio/l16', sample_rate: 24000 },
          generation_config: { speech_config: [{ voice }] } }
      : { generation_config: { thinking_level: effort, max_output_tokens: 4096 } }
    const timeout = AbortSignal.timeout(30000)
    const signal = stop ? AbortSignal.any([stop, timeout]) : timeout
    signal.throwIfAborted()
    const settle = reserve(name)
    const usage: Usage = { model: name, audioSeconds: 0 }
    try {
      const result = await providers[audio ? 'gemini' : provider]({ model: name, input, ...request }, part => {
        if (audio && part.type === 'audio' && part.data) {
          usage.audioSeconds += Buffer.byteLength(part.data, 'base64') / 48000
          receive(part.data)
        }
        if (!audio && part.type === 'text' && part.text) receive(part.text)
      }, signal)
      usage.input = result?.total_input_tokens
      usage.output = result?.total_output_tokens
      const { input: tokens, output } = usage
      if (tokens == null || output == null) return
      const thoughts = result?.total_thought_tokens ?? (result?.total_tokens == null
        ? (audio ? 0 : undefined) : result.total_tokens - tokens - output)
      usage.thoughts = thoughts
      if (thoughts != null && [tokens, output, thoughts].every(n => Number.isSafeInteger(n) && n >= 0))
        usage.usd = (tokens * inRate + (output + thoughts) * outRate) / 1e6
    } catch (error) {
      if (error instanceof Error && error.cause === 429) rateLimits++
      throw error
    } finally {
      settle(usage)
    }
  }
  return { ...config, run, get rateLimits() { return rateLimits } }
}

export type Models = ReturnType<typeof createModels>

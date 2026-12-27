import { ttsSampleRate, type InteractionEvent, type VoiceTransport } from './model_config.ts'

type Post = (path: '/api/decision' | '/v1beta/interactions?alt=sse', body: unknown, signal: AbortSignal) => Promise<Response>

async function* chunks(response: Response, limit: number) {
  if (!response.body) throw new Error('voice response missing body')
  const reader = response.body.getReader(), decoder = new TextDecoder('utf-8', { fatal: true })
  let size = 0
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) { yield decoder.decode(); return }
      if ((size += value.byteLength) > limit) throw new Error('voice response too large')
      yield decoder.decode(value, { stream: true })
    }
  } finally { await reader.cancel().catch(() => {}); reader.releaseLock() }
}

async function* events(response: Response): AsyncGenerator<InteractionEvent> {
  if (!response.ok) {
    const rejected = response.status === 429
    let body = ''
    if (rejected) try { for await (const chunk of chunks(response, 65_536)) body += chunk } catch {}
    else await response.body?.cancel()
    const seconds = Number(response.headers.get('retry-after'))
    yield { type: 'error', status: response.status, rejected, dailyMs: /per ?day/i.test(body) ? (Number.isSafeInteger(seconds) && seconds > 0 ? seconds : 3600) * 1000 : undefined }
    return
  }
  if (!response.headers.get('content-type')?.startsWith('text/event-stream')) throw new Error('invalid voice stream')
  let pending = ''
  const steps = new Map<number, string>()
  for await (const chunk of chunks(response, 32_000_000)) {
    pending += chunk
    let separator: RegExpMatchArray | null
    while ((separator = pending.match(/\r?\n\r?\n/))) {
      const frame = pending.slice(0, separator.index)
      pending = pending.slice(separator.index! + separator[0].length)
      const data = frame.split(/\r?\n/).filter(line => line.startsWith('data:')).map(line => line.slice(5).trimStart()).join('\n')
      if (!data || data === '[DONE]') continue
      const value = JSON.parse(data)
      if (value.event_type === 'step.start') steps.set(value.index, value.step?.type)
      else if (value.event_type === 'step.stop') steps.delete(value.index)
      else if (value.event_type === 'step.delta' && steps.get(value.index) === 'model_output') {
        const delta = value.delta
        if (delta?.type === 'text' && typeof delta.text === 'string') yield { type: 'text', text: delta.text }
        else if (delta?.type === 'audio' && typeof delta.data === 'string' && !delta.uri
          && (!delta.mime_type || delta.mime_type === 'audio/l16')
          && (!delta.sample_rate || delta.sample_rate === ttsSampleRate) && (!delta.channels || delta.channels === 1)
          && /^[A-Za-z0-9+/]+={0,2}$/.test(delta.data)) yield { type: 'audio', pcm16: Buffer.from(delta.data, 'base64') }
        else throw new Error('unexpected voice output')
      } else if (value.event_type === 'interaction.completed') {
        if (value.interaction?.status === 'completed') yield { type: 'complete', usage: value.interaction.usage }
        else yield { type: 'error', status: 502 }
        return
      } else if (value.event_type === 'error') {
        yield { type: 'error', status: value.error?.code === 429 || value.error?.status === 'RESOURCE_EXHAUSTED' ? 429 : 502 }
        return
      }
    }
  }
}

export function voiceTransport(post: Post): VoiceTransport {
  return {
    async decision(path, body, signal) {
      signal.throwIfAborted()
      const response = await post(path, body, signal)
      if (!response.ok) { await response.body?.cancel(); return { status: response.status, body: null } }
      let data = ''
      for await (const chunk of chunks(response, 65_536)) data += chunk
      return { status: response.status, body: JSON.parse(data) }
    },
    async *interaction(_path, body, signal) {
      signal.throwIfAborted()
      yield* events(await post('/v1beta/interactions?alt=sse', body, signal))
    },
  }
}

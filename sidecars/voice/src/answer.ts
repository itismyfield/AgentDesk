import type { Models } from './model_config.ts'
import type { Clip } from './spoken_history.ts'
import { synthesize } from './tts.ts'

interface Output {
  history?: readonly string[]
  say(clip: Clip): void
  cancel(): void
  signal: AbortSignal
}

function sentence(text: string) {
  const visible = text.replace(/`[^`]*(?:`|$)/g, code => ' '.repeat(code.length))
  for (const match of visible.matchAll(/[。?!！？]+|\.(?=\s|$|[가-힣])/g)) {
    const end = match.index + match[0].length
    if (end === visible.length && /\d\.$/.test(visible)) continue
    if (!/(?:\b(?:Mr|Mrs|Dr|Prof|etc)|\b[A-Za-z]|(?:[A-Za-z]\.)+[A-Za-z])\.$/i.test(visible.slice(0, end)))
      return end
  }
  return 0
}

export async function answer(models: Models, prompt: string, output: Output,
  mark: (stage: string) => void = () => {}) {
  if (output.signal.aborted) return ''
  let text = ''
  let split = 0
  let first: Promise<void> | undefined
  let failed = false
  async function read(part: string) {
    if (!part || failed || output.signal.aborted) return
    try {
      const clip = await synthesize(models, part, output.signal, () => mark('pcm'))
      if (!output.signal.aborted) output.say(clip)
    } catch {
      failed = true
      output.cancel()
    }
  }
  try {
    const context = JSON.stringify({ heard: output.history ?? [], question: prompt })
    await models.run(false, '친근한 한국어 반말로 짧게 대답해. 실행하지 않은 일을 약속하지 마.\n' + context, chunk => {
      if (!text) mark('text')
      text += chunk
      if (!first) split = sentence(text)
      if (!first && split) {
        mark('sentence')
        first = read(text.slice(0, split).trim())
      }
    })
    mark('complete')
    if (!split) mark('sentence')
    await first
    await read(text.slice(split).trim())
    return text
  } catch (error) {
    output.cancel()
    throw error
  }
}

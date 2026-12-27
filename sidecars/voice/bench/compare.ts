import { answer } from '../src/answer.ts'
import { createModels, type Reserve } from '../src/model_config.ts'
import { synthesize } from '../src/tts.ts'

const prompt = '현재 12건 중 7건 완료, 2건 실패, 나머지는 대기야. 상태와 남은 수를 두 문장으로 설명해 줘.'
const budget = Number(process.env.VOICE_EXPERIMENT_REMAINING_USD)
if (!process.env.GEMINI_API_KEY || !(budget > 0 && budget <= 10)) throw new Error('key and remaining budget required')
const listen = (pcm: Buffer) => { if (process.env.VOICE_PCM === '1') process.stdout.write(pcm) }
let reserved = 0
let spent = 0
let uncertain = false
const reserve: Reserve = model => {
  const limit = model.endsWith('-tts') ? 0.21 : 0.04
  if (uncertain || spent + reserved + limit > budget) throw new Error('budget exhausted')
  reserved += limit
  return usage => {
    console.error(usage)
    if (usage.usd === undefined) uncertain = true
    else {
      reserved -= limit
      spent += usage.usd
    }
  }
}

async function compare(model: string, effort: string) {
  const models = createModels(reserve, { model, effort })
  const start = performance.now()
  const timings: Record<string, number> = {}
  const mark = (stage: string) => { timings[stage] ??= Math.round(performance.now() - start) }
  const stop = new AbortController()
  let end = 0
  const text = await answer(models, prompt, {
    signal: stop.signal, cancel: () => stop.abort(),
    say({ pcm16 }) {
      mark('splitReady')
      const ready = Math.round(performance.now() - start)
      if (end) timings.bufferGap = Math.max(0, ready - end)
      end = Math.max(ready, end) + pcm16.length / 32
      listen(pcm16)
    },
  }, mark)
  mark('splitDone')
  console.error({ model, effort, text, timings, rateLimits: models.rateLimits })
  if (stop.signal.aborted || uncertain || !text.trim()) return false
  mark('wholeStart')
  const whole = await synthesize(models, text, undefined, () => mark('wholePcm'))
  mark('wholeReady')
  listen(whole.pcm16)
  console.error({ model, wholeMs: timings.wholeReady - timings.wholeStart,
    firstPcmMs: timings.wholePcm - timings.wholeStart })
  return !uncertain
}

try {
  if (await compare('gemini-helium', 'medium')) await compare('gemini-3.5-flash-lite', 'low')
} finally {
  console.error({ spent, reserved, uncertain })
}

import { mkdtempDisposableSync } from 'node:fs'
import { hostname, tmpdir } from 'node:os'
import { join } from 'node:path'
import { modelConfig, type VoiceTransport } from '../src/model_config.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { VoiceScope } from '../src/classify.ts'
import { answer, taskName } from '../src/answer.ts'

const user = { generation: 1, userId: 'fixture', text: '오늘 기분이 어때?', confidence: 1 }
const utterance = '오늘은 기분이 좋아. 산책하기 좋은 날이야. 같이 걸을래?'
const io: VoiceTransport = {
  async decision() { throw new Error('not a classification benchmark') },
  async *speech() { yield { type: 'audio', pcm16: Buffer.alloc(3200) } },
  async *interaction() {
    for (const part of ['오늘은 기분이 좋아. ', '산책하기 좋은 날이야. ', '같이 걸을래?']) yield { type: 'text', text: part }
    yield { type: 'complete', usage: { total_input_tokens: 10, total_output_tokens: 10, total_thought_tokens: 0, total_tokens: 20 } }
  },
}
const binding = { ownerId: 'fixture', generation: 1, ownerVerified: true, externalConsent: true }
if (process.argv[2] === '--task-names') {
  const { approved, gemini } = await import('../src/main.ts')
  const { discord } = await import('../src/gateway.ts')
  const settings = approved(process.env), key = process.env.GEMINI_API_KEY
  if (!settings?.budget.experiment || process.env.VOICE_HOST !== hostname() || !key) throw new Error('voice experiment not approved')
  using db = openVoiceDb(discord.stateDir, true)
  const scope = new VoiceScope(binding, new VoiceBudget(db, settings.budget))
  const transport = gemini(fetch, key)
  const requests = [
    '스마트홈한테 회의실 프로젝터가 켜지는지 봐 달라고 해', '오비서한테 지난달 회의록 찾아 달라고 해 줘',
    '오늘 할 일에 화분 물 주기를 적어 줘', '서고지기에게 새 책 목록 정리를 부탁해',
    '두 전시회 일정을 비교해 줘', '가상 마을 축제 안내문 초안을 만들어 줘',
    '연습용 달력에서 겹치는 약속이 있는지 찾아 줘', '다음 독서 모임에 읽을 책을 추천해 줘',
    '온실 센서 기록이 비는 이유를 조사해 봐', '여행 준비물 목록에서 빠진 게 있는지 살펴봐 줘',
  ]
  for (const [index, text] of requests.entries()) {
    const start = performance.now()
    const { length, name } = await taskName(scope, { ...user, text }, settings.config, transport)
    console.log(JSON.stringify({ sample: index + 1, model: settings.config.model, length, accepted: !!name, ms: performance.now() - start }))
  }
} else {
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-compare-'))
  using db = openVoiceDb(dir.path)
  for (const config of [modelConfig(), modelConfig({ model: 'gemini-3.5-flash-lite', effort: 'low' })]) {
    for (const split of [false, true]) {
      const scope = new VoiceScope(binding, new VoiceBudget(db))
      let clips = 0
      const result = await answer(scope, user, config, io, () => { clips++ }, split)
      console.log(JSON.stringify({ mock: true, model: config.model, effort: config.effort, split, clips, complete: result.text === utterance,
        firstTextMs: result.firstTextMs, firstClipMs: result.firstClipMs, actualUsd: 0 }))
    }
  }
}

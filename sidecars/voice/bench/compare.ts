import { mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { modelConfig, type VoiceTransport, type InteractionRequest } from '../src/model_config.ts'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { VoiceScope } from '../src/classify.ts'
import { answer } from '../src/answer.ts'

const user = { generation: 1, userId: 'fixture', text: '오늘 기분이 어때?', confidence: 1 }
const utterance = '오늘은 기분이 좋아. 산책하기 좋은 날이야. 같이 걸을래?'
const io: VoiceTransport = {
  async decision() { throw new Error('not a classification benchmark') },
  async *interaction(_path, request: InteractionRequest) {
    if (request.response_format.type === 'audio') yield { type: 'audio', pcm16: Buffer.alloc(3200) }
    else for (const part of ['오늘은 기분이 좋아. ', '산책하기 좋은 날이야. ', '같이 걸을래?']) yield { type: 'text', text: part }
    yield { type: 'complete', usage: { total_input_tokens: 10, total_output_tokens: 10, total_thought_tokens: 0, total_tokens: 20 } }
  },
}
using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-compare-'))
using db = openVoiceDb(dir.path)
for (const config of [modelConfig(), modelConfig({ model: 'gemini-3.5-flash-lite', effort: 'low' })]) {
  for (const split of [false, true]) {
    const scope = new VoiceScope({ ownerId: 'fixture', generation: 1, ownerVerified: true, externalConsent: true }, new VoiceBudget(db))
    let clips = 0
    const result = await answer(scope, user, config, io, () => { clips++ }, split)
    console.log(JSON.stringify({ mock: true, model: config.model, effort: config.effort, split, clips, complete: result.text === utterance,
      firstTextMs: result.firstTextMs, firstClipMs: result.firstClipMs, actualUsd: 0 }))
  }
}

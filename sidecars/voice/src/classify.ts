import type { VoiceTransport } from './model_config.ts'
import type { VoiceBudget } from './budget.ts'

export interface Utterance {
  generation: number
  userId: string
  text: string
  confidence: number | null
}
export class VoiceScope {
  private owner: string
  private generation: number
  private allowed: boolean
  private consent = new AbortController()
  readonly budget: VoiceBudget
  constructor(binding: { ownerId: string; generation: number; ownerVerified: boolean; externalConsent: boolean }, budget: VoiceBudget) {
    this.owner = binding.ownerId
    this.generation = binding.generation
    this.allowed = binding.ownerVerified === true && binding.externalConsent === true && !!binding.ownerId
    this.budget = budget
  }
  accepts(u: Utterance) {
    return this.allowed && !this.consent.signal.aborted && this.budget.remaining() > 0
      && u.userId === this.owner && u.generation === this.generation
      && typeof u.text === 'string' && !!u.text.trim() && Buffer.byteLength(u.text) <= 8192
      && (u.confidence === null || (Number.isFinite(u.confidence) && u.confidence >= 0.9 && u.confidence <= 1))
  }
  begin(u: Utterance, model: Parameters<VoiceBudget['reserve']>[0], request: object | string, requestSignal?: AbortSignal) {
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request not permitted')
    const maxInput = typeof request === 'string' ? [...request].length : Buffer.byteLength(JSON.stringify(request)) + 1024
    const settle = this.budget.reserve(model, model === 'gemini-decision-2' ? maxInput * 2 : maxInput)
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request expired')
    return { settle, signal: AbortSignal.any([this.consent.signal, AbortSignal.timeout(this.budget.remaining()), ...(requestSignal ? [requestSignal] : [])]) }
  }
  get signal() { return this.consent.signal }
  leave() { this.consent.abort() }
}

export type Intent = 'status' | 'research' | 'stop' | 'work' | 'chat' | 'think' | 'approval' | 'not_for_me' | 'repeat' | 'stop_speaking'
type Choice = Intent | 'side_talk' | 'backchannel'
export type Classified = { intent: Intent; route: 'direct' | 'approval-draft' | 'conversation' | 'none'; uncertain?: Intent | 'unknown' }
export type Said = { role: 'user' | 'assistant'; text: string }
export type Scene = { opening?: boolean; recent: Said[]; speaking: boolean; assistant_asked: boolean; waiting_decision: boolean; agents?: string[] }
const options = [['status', '이 방에서 도는 작업의 진행을 묻는 말'], ['research', '저장소·이슈·파일·서버를 새로 읽거나 조사하거나 초안을 쓰라는 요청. 에이전트 이름을 부르며 조사나 확인을 맡기거나 물어보라는 말도 포함한다'], ['stop', '도는 작업을 멈추라는 요청'],
  ['stop_speaking', '비서가 지금 하는 말만 그만하라는 요청. 작업은 그대로 둔다'],
  ['work', '저장소·이슈·파일·서버의 변경·착지·삭제·강제 정리, 외부 전송·결제 등 실행 요청'], ['approval', '기다리는 결정을 승인하거나 거절하는 말'],
  ['chat', '사실이나 짧은 질문, 일상 대화. 들리는지 묻기, 자기소개, 앞말이나 이미 맡긴 조사의 결과 묻기, 짧게 되묻기, 비서가 물은 말에 답하기, 대화 내용을 기억·정정·확인하기'], ['repeat', '비서가 방금 한 말을 되묻기'],
  ['think', '새 조사나 실행 없이 함께 의논하거나 계산하기, 여러 조건을 따져 길게 생각해야 하는 질문, 이야기 짓기. 짧게 말해도 의논과 계산은 여기에 속한다'],
  ['side_talk', '이름이나 호칭으로 비서도 agents도 아닌 다른 사람을 불러 한 말. 그 사람에게 한 부탁과 질문도 포함한다'],
  ['backchannel', '응답을 기대하지 않는 단순 맞장구나 감탄, 기침. 비서의 질문에 대한 대답은 대화다'],
  ['not_for_me', '혼잣말 등 그 밖에 비서에게 한 말이 아닌 경우']]
const routes: Partial<Record<Intent, Classified['route']>> = { chat: 'conversation', think: 'conversation', repeat: 'conversation', work: 'approval-draft', approval: 'none', not_for_me: 'none', stop_speaking: 'none' }
const minimum: Record<Choice, number> = { status: 0.7, chat: 0, think: 0, repeat: 0, not_for_me: 0.9, side_talk: 0.7, backchannel: 0.7,
  stop_speaking: 0.5, research: 0.7, work: 0.8, approval: 0.9, stop: 0.9 }

async function decide(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, request: object, discarded?: AbortSignal) {
  const { signal, settle } = scope.begin(u, 'gemini-decision-2', request, AbortSignal.any([AbortSignal.timeout(3000), ...(discarded ? [discarded] : [])]))
  const response = await io.decision('/api/decision', request, signal)
  settle(undefined, response.status)
  if (!signal.aborted && scope.accepts(u) && response.status === 200)
    return response.body as { answer?: string; confidence?: number; probabilities?: Record<string, number> } | null
}

export async function specialist(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, fields: [string, string][]) {
  try {
    const value = await decide(scope, u, io, { format: 'choice', state: u.text,
      question: '음성으로 받은 요청을 맡을 곳 하나를 고른다. 요청이 보기의 담당이 아닌 다른 이름을 불러 일을 시키면 내용과 상관없이 unlisted를 고른다. 이름을 부르지 않았으면 담당 분야에 분명히 들어맞을 때만 그 담당을 고르고 아니면 none을 고른다.',
      options: [...fields, ['none', '맡을 곳 없음. 특정 담당의 일이 아니거나 어느 담당의 일인지 분명하지 않은 요청'],
        ['unlisted', '보기의 담당이 아닌 다른 이름을 불러 그에게 일을 맡기거나 시키는 요청. 일의 내용에 나온 사람은 부른 이름이 아니다']] })
    if (value?.answer === 'unlisted') return value.answer
    return fields.find(([id]) => id === value?.answer && Number(value.probabilities?.[id]) > 0.6)?.[0]
  } catch { return }
}

export async function classify(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, scene?: Scene, discarded?: AbortSignal): Promise<Classified | undefined> {
  if (!scope.accepts(u) || discarded?.aborted) return
  const fallback = (uncertain: Classified['uncertain'] = 'unknown'): Classified | undefined =>
    scope.accepts(u) && !discarded?.aborted ? { intent: 'chat', route: 'conversation', uncertain } : undefined
  try {
    const request = { format: 'choice', question: 'utterance의 의도 분류. recent는 앞말이다. assistant_asked가 참이면 짧은 대답도 대화로 보고, 앞말의 정정과 되묻기는 대화로 이어 간다. agents는 일을 맡길 수 있는 에이전트 이름이다.', options, state: { ...scene, utterance: u.text } }
    const value = await decide(scope, u, io, request, discarded)
    if (!value || !options.some(([key]) => key === value.answer)) return fallback()
    const choice = scene?.assistant_asked && value.answer === 'backchannel' ? 'not_for_me' : value.answer as Choice
    const intent = choice === 'side_talk' || choice === 'backchannel' ? 'not_for_me' : choice
    const { confidence, probabilities: p } = value
    if (typeof confidence !== 'number' || !(confidence >= 0 && confidence <= 1)) return fallback(intent)
    if (scene?.opening && intent === 'not_for_me' && !(choice === 'side_talk' && confidence >= minimum.side_talk)) return fallback(intent)
    const quiet = intent === 'not_for_me' && !scene?.assistant_asked && p && p.backchannel + p.side_talk + p.not_for_me >= minimum[choice]
    if (confidence < minimum[choice] && !quiet) return fallback(intent)
    return { intent, route: routes[intent] ?? 'direct' }
  } catch { return fallback() }
}

export function turnRequest(scope: VoiceScope, u: Utterance, result: Classified) {
  if (!scope.accepts(u) || !['status', 'research', 'work'].includes(result.intent)) return
  return { request: u.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. '
    + (result.route === 'direct' ? '읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다.' : '글 승인 전 실행하지 않는다.') }
}

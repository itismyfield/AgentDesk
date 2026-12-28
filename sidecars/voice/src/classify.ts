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
  begin(u: Utterance, model: Parameters<VoiceBudget['reserve']>[0], request: object, requestSignal?: AbortSignal) {
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request not permitted')
    const maxInput = Buffer.byteLength(JSON.stringify(request)) + 1024
    const settle = this.budget.reserve(model, model === 'gemini-decision-2' ? maxInput * 2 : maxInput)
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request expired')
    return { settle, signal: AbortSignal.any([this.consent.signal, AbortSignal.timeout(this.budget.remaining()), ...(requestSignal ? [requestSignal] : [])]) }
  }
  get signal() { return this.consent.signal }
  leave() { this.consent.abort() }
}

export type Intent = 'status' | 'research' | 'stop' | 'work' | 'chat' | 'approval' | 'not_for_me' | 'repeat' | 'stop_speaking'
export type Classified = { intent: Intent; route: 'direct' | 'approval-draft' | 'conversation' | 'none'; uncertain?: Intent | 'unknown' }
export type Said = { role: 'user' | 'assistant'; text: string }
export type Scene = { recent: Said[]; speaking: boolean; waiting_decision: boolean }
const options = [['status', '이 방에서 도는 작업의 진행을 묻는 말'], ['research', '저장소·이슈·파일·서버를 읽거나 조사하거나 초안을 쓰라는 요청'], ['stop', '도는 작업을 멈추라는 요청'],
  ['stop_speaking', '비서가 지금 하는 말만 그만하라는 요청. 작업은 그대로 둔다'],
  ['work', '저장소·이슈·파일·서버의 변경·착지·삭제·강제 정리, 외부 전송·결제 등 실행 요청'], ['approval', '기다리는 결정을 승인하거나 거절하는 말'],
  ['chat', '비서와 나누는 대화. 들리는지 묻기, 자기소개, 앞말 묻기, 짧게 되묻기, 비서가 물은 말에 답하기, 이 대화에서 나눈 말을 기억하거나 고쳐 말하거나 확인해 달라는 부탁을 포함한다'], ['repeat', '비서가 방금 한 말을 되묻기'],
  ['not_for_me', '다른 사람을 불러 한 질문이나 지시, 혼잣말, 감탄, 단순 맞장구, 기침. 비서에게 한 정정·되묻기나 비서의 질문에 대한 답은 대화다']]
const routes: Partial<Record<Intent, Classified['route']>> = { chat: 'conversation', repeat: 'conversation', work: 'approval-draft', approval: 'none', not_for_me: 'none', stop_speaking: 'none' }
const minimum: Record<Intent, number> = { status: 0.7, chat: 0, repeat: 0, not_for_me: 0, stop_speaking: 0.5, research: 0.7, work: 0.8, approval: 0.9, stop: 0.9 }
export const halt = /^\s*(그만|멈춰|멈추|조용|스톱|잠깐)/

function directed(text: string) {
  if (halt.test(text) || /^(?:비서|에이전트데스크)(?:야|님)?(?:[\s,.!?]|$)/.test(text)) return true
  if (/^(?:[가-힣]{2,4}[아야]|[가-힣]{1,4}\s*(?:씨|님))(?=[\s,!?，])/u.test(text)) return false
  return /[?？]$|(?:줘|주세요|줄래|봐|해|만|다시|이어서)[.!~…]*$/.test(text)
}

export async function classify(scope: VoiceScope, u: Utterance, io: VoiceTransport, scene?: Scene): Promise<Classified | undefined> {
  if (!scope.accepts(u)) return
  const addressed = directed(u.text.trim())
  const fallback = (uncertain: Classified['uncertain'] = 'unknown'): Classified | undefined => {
    if (!scope.accepts(u)) return
    if ((uncertain === 'unknown' || uncertain === 'not_for_me') && !addressed)
      return { intent: 'not_for_me', route: 'none' }
    return { intent: 'chat', route: 'conversation', uncertain }
  }
  try {
    const request = { format: 'choice', question: 'utterance의 의도 분류. 나머지는 앞말과 지금 상황이다', options, state: { ...scene, utterance: u.text } }
    const { signal, settle } = scope.begin(u, 'gemini-decision-2', request, AbortSignal.timeout(3000))
    const response = await io.decision('/api/decision', request, signal)
    settle(undefined, response.status)
    if (signal.aborted || !scope.accepts(u)) return fallback()
    const value = response.body as { answer?: Intent; confidence?: number } | null
    if (response.status !== 200 || !value || !options.some(([key]) => key === value.answer)) return fallback()
    const intent = value.answer!
    const threshold = intent === 'not_for_me' && addressed ? 0.9 : minimum[intent]
    if (!Number.isFinite(value.confidence) || value.confidence! < threshold || value.confidence! > 1) return fallback(intent)
    return { intent, route: routes[intent] ?? 'direct' }
  } catch { return fallback() }
}

export function turnRequest(scope: VoiceScope, u: Utterance, result: Classified) {
  if (!scope.accepts(u) || !['status', 'research', 'work'].includes(result.intent)) return
  return { request: u.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. '
    + (result.route === 'direct' ? '읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다.' : '글 승인 전 실행하지 않는다.') }
}

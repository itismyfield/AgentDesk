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

export type Intent = 'status' | 'research' | 'stop' | 'work' | 'chat' | 'approval'
export type Classified = { intent: Intent; route: 'direct' | 'approval-draft' | 'conversation' }
const options = [['status', '상태 질문'], ['research', '읽기·조사·초안 작성만'], ['stop', '멈춤 요청'],
  ['work', '변경·착지·삭제·강제 정리·외부 전송·결제 등 실행 요청'], ['chat', '도구를 쓰지 않는 잡담'], ['approval', '권한이 필요한 요청 또는 승인 발화']]
const minimum: Record<Intent, number> = { status: 0, chat: 0, research: 0.7, work: 0.8, approval: 0.9, stop: 0.9 }

export async function classify(scope: VoiceScope, u: Utterance, io: VoiceTransport): Promise<Classified | 'clarify' | undefined> {
  if (!scope.accepts(u)) return
  try {
    const request = { format: 'choice', question: '발화의 의도 분류', options, state: u.text }
    const { signal, settle } = scope.begin(u, 'gemini-decision-2', request)
    const response = await io.decision('/api/decision', request, signal)
    settle(undefined, response.status)
    if (signal.aborted || !scope.accepts(u)) return
    const value = response.body as { answer?: Intent; confidence?: number } | null
    if (response.status !== 200 || !value || !options.some(([key]) => key === value.answer)
      || !Number.isFinite(value.confidence) || value.confidence! < minimum[value.answer!] || value.confidence! > 1) return 'clarify'
    const intent = value.answer!
    return { intent, route: intent === 'chat' ? 'conversation' : ['status', 'research', 'stop'].includes(intent) ? 'direct' : 'approval-draft' }
  } catch { if (scope.accepts(u)) return 'clarify' }
}

export function turnRequest(scope: VoiceScope, u: Utterance, result: Classified) {
  if (!scope.accepts(u) || result.route === 'conversation' || result.intent === 'stop') return
  return { request: u.text, note: '음성에서 온 요청, 잘못 들었을 수 있음. '
    + (result.route === 'direct' ? '읽기·조사만 한다. 바꾸는 일이 필요하면 멈추고 글로 묻는다.' : '글 승인 전 실행하지 않는다.') }
}

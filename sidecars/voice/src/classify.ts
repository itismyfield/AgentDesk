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
  begin(u: Utterance, model: Parameters<VoiceBudget['reserve']>[0], request: object | string, requestSignal?: AbortSignal, outlivesCall = false) {
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request not permitted')
    const maxInput = typeof request === 'string' ? [...request].length : Buffer.byteLength(JSON.stringify(request)) + 1024
    const settle = this.budget.reserve(model, model === 'gemini-decision-2' ? maxInput * 2 : maxInput)
    if (!this.accepts(u) || requestSignal?.aborted) throw new Error('voice request expired')
    return { settle, signal: AbortSignal.any([...(outlivesCall ? [] : [this.consent.signal]), AbortSignal.timeout(this.budget.remaining()), ...(requestSignal ? [requestSignal] : [])]) }
  }
  get signal() { return this.consent.signal }
  leave() { this.consent.abort() }
}

export type Intent = 'recall' | 'status' | 'research' | 'stop' | 'work' | 'chat' | 'think' | 'approval' | 'not_for_me' | 'repeat' | 'stop_speaking'
type Choice = Intent | 'side_talk' | 'backchannel' | 'agent_status'
export type Classified = { intent: Intent; route: 'direct' | 'conversation' | 'none'; uncertain?: Intent | 'unknown'; mixed?: true; agentStatus?: true; silence?: 'backchannel' | 'notForMe' }
export type AgentWork = 'active' | 'ended' | 'none'
export type Said = { role: 'user' | 'assistant'; text: string }
export type Scene = { opening?: boolean; recent: Said[]; speaking: boolean; assistant_asked: boolean; waiting_decision: boolean; agents?: string[] }
const options = [['status', '이 통화나 이 방에서 이미 맡긴 작업의 진행이나 결과를 묻는 말'],
  ['agent_status', 'agents에 있거나 이름을 부른 에이전트, 또는 이름을 부른 프로젝트가 지금 무엇을 하는지, 어디까지 됐는지 묻는 말. 이 통화에서 맡긴 작업을 가리키면 status다'],
  ['research', '저장소·이슈·파일·서버를 새로 읽거나 조사하거나 초안을 쓰라는 요청. 조사나 확인, 창작을 누구한테 맡기거나 시키거나 물어보라고 비서에게 한 말도 포함하며, 그 이름이 agents에 없거나 이름 없이 다른 담당이라고만 해도 된다. 다른 사람이 부탁했다는 이야기는 대화다'], ['stop', '방금 맡긴 일이나 도는 작업을 멈추거나 취소하라는 요청'],
  ['recall', '사용자와 사용자 주변의 사람, 물건, 장소, 약속, 전에 정한 것에 관한 사실을 묻거나 확인하는 질문. 기억에서 찾으라고 하지 않은 짧은 물음도 여기에 속한다. 새로 기억하라는 부탁과 이번 대화에서 방금 한 말은 제외한다'],
  ['stop_speaking', '비서가 지금 하는 말만 그만하라는 요청. 작업은 그대로 둔다'],
  ['work', '저장소·이슈·파일·서버의 변경·착지·삭제·강제 정리, 외부 전송·결제 등 실행 요청. 그 일을 누구한테 시키라고 비서에게 한 말도 포함한다. 무엇을 나중을 위해 남겨 달라, 적어 달라, 기억해 달라는 부탁도 포함한다'], ['approval', '기다리는 결정을 승인하거나 거절하는 말'],
  ['chat', '누가 물어도 답이 같은 일반 상식, 인사와 일상 대화. 들리는지 묻기, 자기소개, 앞말이나 이미 맡긴 조사의 결과 묻기, 짧게 되묻기, 비서가 물은 말에 답하기, 방금 말한 내용을 정정하거나 알아들었는지 확인하기, 따라 말해 보기. "장소는 북문이야. 확인해 줘"도 여기에 속한다'], ['repeat', '비서가 방금 한 말을 되묻기'],
  ['think', '새 조사나 실행 없이 함께 의논하거나 계산하기, 여러 조건을 따져 길게 생각해야 하는 질문, 이야기 짓기. 짧게 말해도 의논과 계산은 여기에 속한다'],
  ['side_talk', '비서도 agents도 아닌 옆 사람을 «누구야, 누구님» 하고 불러 그 사람에게 바로 한 말. 그 사람에게 한 부탁과 질문도 포함한다. «누구한테 해 줘, 맡겨 줘, 하라고 해»처럼 비서에게 시킨 말은 모르는 이름이 나와도 제외한다'],
  ['backchannel', '응답을 기대하지 않는 단순 맞장구나 감탄, 기침. 비서의 질문에 대한 대답은 대화다'],
  ['not_for_me', '혼잣말 등 그 밖에 비서에게 한 말이 아닌 경우']]
const routes: Partial<Record<Intent, Classified['route']>> = { chat: 'conversation', think: 'conversation', repeat: 'conversation', approval: 'none', not_for_me: 'none', stop_speaking: 'none' }
const minimum: Record<Choice, number> = { recall: 0.7, status: 0.7, chat: 0, think: 0, repeat: 0, not_for_me: 0.9, side_talk: 0.7, backchannel: 0.7,
  stop_speaking: 0.5, research: 0.7, agent_status: 0.5, work: 0.7, approval: 0.9, stop: 0.9 }

async function decide(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, request: object, stop: AbortSignal, outlivesCall = false) {
  const { signal, settle } = scope.begin(u, 'gemini-decision-2', request, stop, outlivesCall)
  const response = await io.decision('/api/decision', request, signal)
  settle(undefined, response.status)
  if (!signal.aborted && response.status === 200)
    return response.body as { answer?: string; confidence?: number; probabilities?: Record<string, number> } | null
}

export async function classify(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, scene?: Scene, discarded?: AbortSignal, named?: (action: boolean) => boolean, agentWork?: (projectStatus: boolean) => AgentWork | undefined): Promise<Classified | undefined> {
  if (!scope.accepts(u) || discarded?.aborted) return
  const fallback = (uncertain: Classified['uncertain'] = 'unknown'): Classified | undefined =>
    scope.accepts(u) && !discarded?.aborted ? { intent: 'chat', route: 'conversation', uncertain } : undefined
  try {
    const request = { format: 'choice', question: 'utterance의 의도 분류. recent는 앞말이다. assistant_asked가 참이면 짧은 대답도 대화로 보고, 앞말의 정정과 되묻기는 대화로 이어 간다. agents는 일을 맡길 수 있는 에이전트 이름이다.', options, state: { ...scene, utterance: u.text } }
    const value = await decide(scope, u, io, request, AbortSignal.any([AbortSignal.timeout(3000), ...(discarded ? [discarded] : [])]))
    if (!scope.accepts(u) || !value || !options.some(([key]) => key === value.answer)) return fallback()
    const choice = scene?.assistant_asked && value.answer === 'backchannel' ? 'not_for_me' : value.answer as Choice
    const work = choice === 'agent_status' || choice === 'status' || choice === 'research' ? agentWork?.(choice === 'agent_status') : undefined
    const intent = choice === 'side_talk' || choice === 'backchannel' ? 'not_for_me' : choice === 'agent_status' ? 'status' : choice
    const { confidence, probabilities: p } = value
    if (typeof confidence !== 'number' || !(confidence >= 0 && confidence <= 1)) return fallback(intent)
    if (scene?.opening && intent === 'not_for_me' && !(choice === 'side_talk' && confidence >= minimum.side_talk)) return fallback(intent)
    const quiet = intent === 'not_for_me' && !scene?.assistant_asked && p && p.backchannel + p.side_talk + p.not_for_me >= minimum[choice]
    const action = intent === 'work' || intent === 'research'
    const unsure = confidence < minimum[choice]
    const entrusted = action && p && p.work + p.research >= minimum[choice]
    const askedAgent = choice === 'status' || unsure && !entrusted && p && p.status + p.agent_status >= p.research && p.research + p.status + p.agent_status >= minimum.research
    if (choice === 'agent_status' && (work || !unsure) || work === 'none' && askedAgent)
      return { intent: 'status', route: 'direct', ...(work === 'active' ? {} : { agentStatus: true }) }
    if ((intent === 'think' || intent === 'chat' || action && confidence < minimum[choice]) && named?.(action))
      return { intent: action ? intent : 'research', route: 'direct', mixed: true }
    if (unsure && !quiet && !entrusted) return fallback(intent)
    return { intent, route: routes[intent] ?? 'direct', ...(intent === 'not_for_me' ? { silence: value.answer === 'backchannel' ? 'backchannel' : 'notForMe' } : {}), ...(entrusted && unsure ? { mixed: true } : {}) }
  } catch { return fallback() }
}

const effects = [['delete', '파일·글·기록·브랜치·계정 등을 지우거나 비우거나 없애라는 요청'], ['pay', '돈이 나가는 결제·구매·송금·유료 구독·충전 요청'],
  ['send', '메일·문자·메시지·서류를 회사 밖이나 다른 사람에게 실제로 보내라는 요청. 조사나 초안을 누구한테 맡기라는 말은 제외한다'], ['publish', '글·저장소·자료·앱을 누구나 볼 수 있게 공개하거나 게시하거나 출시하라는 요청'],
  ['none', '넷에 들지 않음. 찾기·조사·요약·초안 쓰기·고치기·합치기·배포·재시작·적어 두기·알려 주기. 이미 지웠거나 보냈거나 결제한 것을 찾거나 확인하기, 그런 기능의 코드 고치기, 지우지 말거나 보내지 말라는 말도 여기에 속한다']]
const effectMinimum = 0.5, askAgainMs = 3000, verdictMs = 10_000

export function consequential(scope: VoiceScope, u: Utterance, io: Pick<VoiceTransport, 'decision'>, discarded: AbortSignal) {
  const started = Date.now(), over = new AbortController()
  let needed = false
  discarded.addEventListener('abort', () => { if (!needed) over.abort() }, { once: true })
  const until = (ms: number) => new Promise<undefined>(done => setTimeout(() => done(undefined), started + ms - Date.now()).unref())
  async function ask() {
    const question = 'utterance가 지금 실제로 하라고 시킨 일의 종류. 낱말이 아니라 시킨 일의 결과로 고른다.'
      + ' 누구한테 맡기거나 시키는 것 자체는 발송이 아니다. 누가 맡든 그 사람이 할 일의 결과를 보고, 그 일이 실제 삭제, 결제, 외부 발송, 공개면 직접 시킨 것과 똑같이 고른다.'
    const request = { format: 'choice', question, options: effects, state: { utterance: u.text } }
    const { answer, confidence } = await decide(scope, u, io, request, over.signal, true) ?? {}
    if (typeof confidence !== 'number' || !effects.some(([key]) => key === answer)) throw new Error('no verdict')
    return answer !== 'none' && confidence >= effectMinimum
  }
  const first = ask(), early = first.catch(() => undefined)
  return async (wanted: () => boolean) => {
    needed = true
    const verdict = await Promise.race([early, until(askAgainMs)])
      ?? (wanted() ? await Promise.race([Promise.any([first, ask()]).catch(() => undefined), until(verdictMs)]) : undefined)
    over.abort()
    return verdict
  }
}

export function turnRequest(request: string, approved: boolean) {
  return { request, note: '음성에서 온 요청이라 잘못 들었을 수 있다. '
    + (approved ? '' : '삭제, 결제, 외부 발송, 공개에 드는 일이 나오면 그 앞에서 멈추고 결정 글로 묻는다. ')
    + '번호를 잘못 들었을 수 있다. 그 번호가 실제로 있고 말의 내용과 맞는지 먼저 보고, 맞지 않으면 바꾸는 일은 하지 말고 답에 적는다. '
    + '답의 첫 문단은 소리 내어 읽을 두 문장이고, 그 첫 문장에 물은 것의 답이나 핵심 결과를 쓴다. 기호 없이, 통화와 같은 친근한 반말로 쓴다.' }
}

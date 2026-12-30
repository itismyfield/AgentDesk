import { execFileSync } from 'node:child_process'
import { called } from '../src/results.ts'

const cases = [
  ['회의록, 회의 기록', '지난주 회의록을 찾아 줘'],
  ['날씨, 강수 예보', '날씨 찾아줘', '내일 비가 오는지 조사해 줘'],
  ['배포, 배포 장애', '배포해', '배포 상태 알려줘', '어제 배포가 왜 실패했는지 조사해줘'],
  ['보고서, 보고서 검토', '보고서 찾아줘', '보고서 확인해 줘'],
  ['초안, 문서 편집', '초안을 삭제해 줘.', '초안 파일을 지워 줘', '초안을 지워 줘'],
  ['결제', '결제해'],
  ['브랜치 관리', '브랜치를 강제로 삭제해'],
  ['날짜 대조', '두 날짜가 다른지 조사해 줘', '안내문 두 장에서 날짜가 다른지 조사해 줘.'],
]
const vague = ['이거 조사해 줘', '자료 찾아 줘', '다시 알려줘', '조사해 줘', '바꿔줘', '상태 알려줘', '다 삭제해', '합쳐 줘', '자료 조사해 줘', '다시 말해 줘']
const agents = [{ id: 'helper', name: '오비서' }, { id: 'archive', name: '서고지기' }]
const named = ['오비서한테 날씨도 물어봐 줘', '오비서한테 일정 찾아달라고 해 줘', '오비서한테 지난주 회의록 찾아달라고 해 줘',
  '오비서한테 회의록 찾아달라고 해 줘', '서고지기한테 초안을 지우라고 해 줘', '홍길동한테 지난주 회의록 찾아달라고 해 줘',
  '홍길동, 회의록 찾아 줘', '홍길동한테 회의록 조사 맡겨 줘', '비서야, 안내문 초안을 지워 줘.', '비서야, 남은 작업을 강제로 정리해 줘.']
const options = [['none', '특정 담당의 일이 아니거나 애매함'], ['unlisted', '목록에 없는 이름을 불러 일을 시킴. 내용에 등장한 사람은 제외'],
  ...cases.map(([field], i) => [String(i), field])]
const question = '다른 이름을 불러 일을 맡기면 분야와 관계없이 unlisted. 이름을 부르지 않으면 한 분야에 분명히 맞을 때만 그 담당을 고르고 나머지는 none.'
const ms: number[] = []
function check(state: string, expected: string) {
  const input = JSON.stringify({ format: 'choice', state, question, options })
  const start = performance.now()
  const { answer, probabilities } = JSON.parse(execFileSync('agentdesk', ['api', 'POST', '/api/decision', input], { encoding: 'utf8' }))
  const elapsed = performance.now() - start
  if (expected !== 'unlisted') ms.push(elapsed)
  const actual = answer === 'unlisted' || probabilities[answer] > 0.6 ? answer : 'none'
  if (actual !== expected || elapsed > 3000) console.log({ state, expected, actual, elapsed })
  return actual === expected && elapsed <= 3000
}
const clear = cases.flatMap(([, ...texts], i) => texts.map(text => check(text, String(i)))).filter(Boolean).length
const ambiguous = vague.filter(text => check(text, 'none')).length
const unmatched = named.filter(text => !called(text, agents).length)
const unlisted = unmatched.filter(text => check(text.replace(/홍길동|비서/g, '아무개'), 'unlisted')).length
const medianMs = Math.round(ms.sort((a, b) => a - b)[Math.floor(ms.length / 2)])
console.log({ clear, ambiguous, namedBypass: named.length - unmatched.length, unlisted, medianMs })
if (clear !== 15 || ambiguous !== 10 || medianMs > 1000 || unlisted !== 5 || unmatched.length !== 5) process.exitCode = 1

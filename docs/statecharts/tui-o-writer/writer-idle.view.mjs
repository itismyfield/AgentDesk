export const title = '출력 writer의 유휴 대기';
export function state({idle}) {
  if (idle.releasedOutput === 'pending') return '중단 직전 행 보류 대기';
  if (idle.awaitingInput && idle.retention === 'pending') return '입력 대기 중 reader 집계 필요';
  if (idle.pending) return `${idle.event} 처리 대기 (${idle.age}초)`;
  if (idle.event !== 'none') return `${idle.event} 처리됨`;
  return `${idle.delay}초 대기 (${idle.left}초 남음)`;
}
export const step = action => ({
  IdleArrive: '변화 발생',
  IdleClock: '1초 경과',
  IdleRelease: '공지 게시 lease 해제',
  IdlePoll: 'writer 처리',
  IdleSkip: '스탬프 일치, 본문 단락',
  IdleAwaitInput: '새 입력 대기',
  IdleRequestHold: '기존 writer 중단',
  IdleHold: '중단 직전 행 보류',
})[action] ?? action;

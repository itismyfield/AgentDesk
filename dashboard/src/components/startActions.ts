import { ApiRequestError } from "../api/httpClient";
import { DIAGNOSIS_PATH } from "../app/routes";

export const startAccessDenied = (error: unknown) => error instanceof ApiRequestError && (error.status === 401 || error.status === 403);

type Copy = readonly [ko: string, en: string];

const actions = [
  {
    id: "daily",
    label: ["루틴 만들기", "Create a routine"],
    description: ["반복 작업의 예약 폼을 열어요.", "Open the form for recurring work."],
    example: ["매일 아침 새 용어 세 개", "Every morning, three new terms"],
    requirement: ["저장 전에 스크립트와 실행 방식을 확인해요.", "Check the script and run mode before saving."],
    path: "/routines?start=daily",
    words: ["정기 작업", "예약", "매일 아침", "daily", "schedule"],
  },
  {
    id: "machine",
    label: ["컴퓨터 연결", "Connect a device"],
    description: ["새 컴퓨터를 연결하는 안내를 열어요.", "Open the guide to connect a new device."],
    example: ["다른 컴퓨터에서 쓰고 싶어", "Use another computer"],
    requirement: ["허브 연결과 운영자 권한을 확인해요.", "Check hub connectivity and operator access."],
    path: "/settings?category=system&start=machine",
    words: ["노드 연결", "다른 컴퓨터", "node", "machine"],
  },
  {
    id: "diagnosis",
    label: ["대화 진단", "Diagnose a reply"],
    description: ["최근 턴 기록에서 멈춘 이유를 확인해요.", "Check recent turns for a possible cause."],
    example: ["답변이 안 와", "No reply"],
    requirement: ["볼 수 있는 에이전트와 턴을 선택해요.", "Select an accessible agent and turn."],
    path: DIAGNOSIS_PATH,
    words: ["응답 지연", "답변이 안 와", "진단", "reply", "transcript"],
  },
  {
    id: "provider",
    label: ["AI 연결", "Connect AI"],
    description: ["AI 계정의 연결 상태를 확인해요.", "Check AI account connections."],
    example: ["AI를 처음 연결하고 싶어", "Connect AI for the first time"],
    requirement: ["로그인은 계정 화면에서 직접 해요.", "Sign in explicitly from the accounts screen."],
    path: "/settings?category=usage",
    words: ["초기 설정", "로그인", "AI setup", "provider", "Claude", "Codex", "agy"],
  },
  {
    id: "project",
    label: ["프로젝트 시작", "Start a project"],
    description: ["기존 프로젝트 목록과 새 초안 작성 화면을 열어요.", "Open projects and the existing draft editor."],
    example: ["새 프로젝트를 만들고 싶어", "Create a new project"],
    requirement: ["등록된 작업공간과 사용 가능한 정의를 선택해요.", "Choose a registered workspace and available definition."],
    path: "/projects",
    words: ["새 프로젝트", "일감", "project", "template"],
  },
] as const satisfies readonly {
  id: string; label: Copy; description: Copy; example: Copy; requirement: Copy; path: string; words: readonly string[];
}[];

export function startActions(isKo: boolean) {
  const i = isKo ? 0 : 1;
  return actions.map(({ id, label, description, example, requirement, path, words }) => ({
    id: `start:${id}`,
    label: label[i],
    hint: `${description[i]} ${example[i]} · ${requirement[i]}`,
    path,
    keywords: [...label, ...description, ...example, ...words],
  }));
}

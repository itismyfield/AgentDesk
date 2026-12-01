import type { ProviderHealth, ProviderStatusLabels } from "../../kit/pro/provider-status";

type Tr = (ko: string, en: string) => string;

/** ProviderStatus copy in the viewer's language; `words` names what each health state means on that screen. */
export function providerStatusLabels(tr: Tr, words: Record<ProviderHealth, string>): Partial<ProviderStatusLabels> {
  return {
    status: words,
    count: (status, count) => `${words[status]} ${count}`,
    provider: tr("프로바이더", "Provider"),
    statusHeading: tr("상태", "Status"),
    refreshNow: tr("다시 불러오기", "Refresh now"),
    checking: tr("확인 중…", "Checking…"),
    refreshed: tr("프로바이더 상태를 다시 불러왔어요.", "Provider status refreshed."),
    refreshFailed: (message) => tr(`다시 불러오지 못했어요: ${message}`, `Refresh failed: ${message}`),
    incidentToggle: (name, status, open, title) =>
      tr(`${name}, ${status}. ${title} ${open ? "접기" : "펼치기"}`, `${name}, ${status}. ${open ? "Hide" : "Show"} detail: ${title}`),
    statusPage: tr("상태 페이지", "Status page"),
    stage: {
      investigating: tr("조사 중", "Investigating"),
      identified: tr("확인됨", "Identified"),
      monitoring: tr("지켜보는 중", "Monitoring"),
      resolved: tr("해결됨", "Resolved"),
    },
  };
}

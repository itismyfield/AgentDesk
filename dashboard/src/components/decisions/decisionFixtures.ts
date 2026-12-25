import type { Decision } from "../../api/decisions";

export const decisionFixture = (patch: Partial<Decision> = {}): Decision => ({
  request_id: "d-1",
  title: "링크 미리보기를 끌까요?",
  context: "**무슨 일인가**\n링크마다 큰 상자가 붙어요.",
  agent_id: "ada",
  created_at: "2026-12-22T00:00:00Z",
  lifecycle: "open",
  selectable: true,
  multiple: false,
  options: [
    { ordinal: 1, label: "전부 끄기", detail: "- 고르면: 링크만 보여요.", recommendation_percent: 92, recommended: false },
    { ordinal: 2, label: "그대로 두기", detail: "- 고르면: 바뀌지 않아요.", recommendation_percent: null, recommended: false },
  ],
  selection: null,
  delivery: null,
  opinion_count: 0,
  images: [],
  conclusion: null,
  closed_at: null,
  discord: { publication: "published", thread_url: "https://discord.com/channels/1/2" },
  ...patch,
});

import { describe, expect, it } from "vitest";
import type { CampaignNodeLive } from "../../api/campaigns";
import { legacyBoard } from "./campaignBoardModel";
import { makeCampaignNode } from "./campaignTestFixtures";

const running = { card_id: "c", card_status: "in_progress", dispatch_type: "implementation", running: true } as CampaignNodeLive;

describe("stage board columns", () => {
  it("lists a ledger by its own status, leads with what needs someone and keeps live work as a mark only", () => {
    const columns = legacyBoard([
      makeCampaignNode("old", { status: "running", updated_at: "2026-09-20T00:00:00Z" }),
      makeCampaignNode("new", { status: "running", updated_at: "2026-09-21T00:00:00Z" }),
      makeCampaignNode("stuck", { status: "running", blocker: "외부 확인", updated_at: "2026-09-19T00:00:00Z" }),
      makeCampaignNode("failed", { status: "failed" }), makeCampaignNode("blocked", { status: "blocked" }), makeCampaignNode("done", { status: "completed" }),
    ], { failed: running, blocked: running });
    expect(columns.map((column) => [column.key, column.done])).toEqual([["pending", false], ["running", false], ["blocked", false], ["failed", false], ["completed", true], ["skipped", true]]);
    expect(columns[1].cards.map((card) => [card.task.id, card.chip])).toEqual([["stuck", "running"], ["new", "running"], ["old", "running"]]);
    for (const [index, status] of [[2, "blocked"], [3, "failed"]] as const) expect(columns[index].cards.map((card) => [card.task.status, card.task.live?.running])).toEqual([[status, true]]);
    expect(legacyBoard([makeCampaignNode("p")]).map((column) => column.key)).toEqual(["pending", "running", "completed", "skipped"]);
  });
});

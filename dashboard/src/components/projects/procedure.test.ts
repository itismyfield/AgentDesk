import { describe, expect, it } from "vitest";
import { makeCampaignNode } from "../campaigns/campaignTestFixtures";
import { legacyTask } from "../campaigns/campaignOverviewModel";
import { movedTasks } from "./BoardMotion";
import { boardStages, type ProcedureStage } from "./procedure";
import { progressOf } from "./progress";
import { workspaceOf } from "./workspaces";

const task = (id: string, patch: Parameters<typeof makeCampaignNode>[1] = {}) => legacyTask(makeCampaignNode(id, patch));

describe("project board columns", () => {
  it("places each task by its recorded stage and folds finished work into one column", () => {
    const stages = boardStages([
      task("a", { status: "pending", phase: null }), task("b", { status: "running", phase: "implement" }),
      task("c", { status: "pending", phase: "review" }), task("d", { status: "completed", phase: "deploy_check" }), task("e", { status: "skipped" }),
    ]);
    expect(Object.fromEntries(stages.map((stage) => [stage.id, stage.tasks.map((item) => item.id)]))).toEqual({
      waiting: ["a"], build: ["b"], review: ["c"], repair: [], merge: [], done: expect.arrayContaining(["d", "e"]),
    });
  });

  it("follows the project's own procedure and never drops a task whose stage it does not name", () => {
    const procedure: ProcedureStage[] = [{ id: "review", label: ["검토", "Check"] }, { id: "done", label: ["끝", "End"], final: true }];
    const stages = boardStages([task("a", { status: "running", phase: "implement" }), task("b", { status: "running", phase: "review" })], procedure);
    expect(stages.map((stage) => [stage.id, stage.tasks.length])).toEqual([["review", 1], ["done", 0], ["unrecorded", 1]]);
  });

  it("moves only the tasks whose column changed", () => {
    expect(movedTasks(new Map([["a", "build"], ["b", "build"]]), new Map([["a", "review"], ["b", "build"], ["new", "build"]]))).toEqual(["a"]);
  });

  it("files a project under the workspace the server names, then under its repository", () => {
    expect(workspaceOf({ workspace: "daily" })).toBe("daily");
    expect(workspaceOf({ running_nodes: [{ issue_url: "https://github.com/example/CookingHeart/issues/1" }] })).toBe("cookingheart");
    expect(workspaceOf({ running_nodes: [] })).toBe("agentdesk");
  });
});

it("leaves skipped work out of progress and keeps whole percentages exact", () => {
  expect(progressOf({ done: 1, total: 2, skipped: 1 })).toEqual({ scope: 1, ratio: 1, percent: 100 });
  expect(progressOf({ done: 29, total: 100, skipped: 0 }).percent).toBe(29);
  expect(progressOf({ done: 0, total: 2, skipped: 2 })).toEqual({ scope: 0, ratio: 0, percent: 0 });
});
